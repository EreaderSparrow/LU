use std::sync::Arc;
use std::sync::atomic::Ordering;

use lu_protocol::ipc::{EventPayload, PowerTransitionKind};
use lu_protocol::telemetry::TelemetryTopic;
use zbus::zvariant::OwnedFd;
use zbus::{Connection, MatchRule, MessageStream};

use crate::state::DaemonState;

/// Subscribes to `org.freedesktop.login1.Manager` `PrepareForSleep` and `PrepareForShutdown`
/// signals and holds a `delay` inhibitor lock so hardware blanking ("Lights Out") executes
/// deterministically before suspend or poweroff.
pub async fn run_logind_power_guardian(state: Arc<DaemonState>) {
    let conn = match Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            state.logger.warn(
                "logind",
                &format!("System D-Bus unavailable ({e}); sleep/shutdown inhibitor disabled."),
            );
            return;
        }
    };

    let mut inhibitor_fd = acquire_delay_inhibitor(&conn).await;
    if inhibitor_fd.is_some() {
        state.logind_inhibitor_active.store(true, Ordering::Release);
        state.logger.info(
            "logind",
            "Acquired systemd-logind sleep/shutdown delay inhibitor.",
        );
    } else {
        state.logger.warn(
            "logind",
            "Could not acquire systemd-logind delay inhibitor; listening for signals only.",
        );
    }

    let Ok(rule) = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .and_then(|b| b.interface("org.freedesktop.login1.Manager"))
        .and_then(|b| b.path("/org/freedesktop/login1"))
        .map(zbus::match_rule::Builder::build)
    else {
        return;
    };

    let Ok(mut stream) = MessageStream::for_match_rule(rule, &conn, Some(16)).await else {
        state.logger.warn(
            "logind",
            "Failed subscribing to org.freedesktop.login1.Manager signal stream.",
        );
        return;
    };

    loop {
        tokio::select! {
            () = state.shutdown_notify.notified() => {
                drop(inhibitor_fd.take());
                state.logind_inhibitor_active.store(false, Ordering::Release);
                break;
            }
            maybe_msg = futures_next(&mut stream) => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };
                let header = msg.header();
                let Some(member) = header.member().map(zbus::names::MemberName::as_str) else {
                    continue;
                };
                let kind = match member {
                    "PrepareForSleep" => PowerTransitionKind::Sleep,
                    "PrepareForShutdown" => PowerTransitionKind::Shutdown,
                    _ => continue,
                };
                let Ok(entering) = msg.body().deserialize::<bool>() else {
                    continue;
                };

                if entering {
                    state.sleep_prepare_count.fetch_add(1, Ordering::Relaxed);
                    state.logger.info(
                        "logind",
                        &format!("Received {member}(true) — running hardware Lights-Out hooks and releasing inhibitor."),
                    );
                    state.execute_power_down_hooks(kind);
                    state.broadcast_event(
                        TelemetryTopic::PowerEvents,
                        EventPayload::PowerTransition { kind, entering: true },
                    );
                    // Release delay inhibitor fd immediately after pre-sleep actions finish.
                    drop(inhibitor_fd.take());
                    state.logind_inhibitor_active.store(false, Ordering::Release);
                } else {
                    state.logger.info(
                        "logind",
                        &format!("Received {member}(false) — resumed; re-acquiring delay inhibitor."),
                    );
                    state.broadcast_event(
                        TelemetryTopic::PowerEvents,
                        EventPayload::PowerTransition { kind, entering: false },
                    );
                    inhibitor_fd = acquire_delay_inhibitor(&conn).await;
                    state
                        .logind_inhibitor_active
                        .store(inhibitor_fd.is_some(), Ordering::Release);
                }
            }
        }
    }
}

async fn acquire_delay_inhibitor(conn: &Connection) -> Option<OwnedFd> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &(
                "shutdown:sleep",
                "LU (lud)",
                "Deterministic RGB Lights-Out and AIO LCD blanking",
                "delay",
            ),
        )
        .await
        .ok()?;
    reply.body().deserialize::<OwnedFd>().ok()
}

async fn futures_next(stream: &mut MessageStream) -> Option<Result<zbus::Message, zbus::Error>> {
    use std::future::poll_fn;
    use std::pin::Pin;
    // `zbus::MessageStream` implements `futures_core::Stream`; poll it directly without adding `futures-util`.
    poll_fn(|cx| zbus::export::futures_core::Stream::poll_next(Pin::new(&mut *stream), cx)).await
}
