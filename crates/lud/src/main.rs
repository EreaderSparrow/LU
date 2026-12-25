mod audio_worker;
mod camera_worker;
mod lcd_worker;
mod logging;
mod logind;
mod rgb_worker;
mod server;
mod state;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use lu_core::ensure_not_root;
use lu_core::xdg::LuPaths;
use tokio::signal::unix::{SignalKind, signal};

use crate::logind::run_logind_power_guardian;
use crate::server::{bind_daemon_socket, cleanup_runtime_files, serve_ipc_loop};
use crate::state::{
    DaemonState, run_observer_gated_audio_spectrum_loop, run_observer_gated_sensor_loop,
};

struct DaemonCliArgs {
    test_root: Option<PathBuf>,
    quiet_stderr: bool,
}

fn parse_args() -> Result<DaemonCliArgs, String> {
    let mut test_root = None;
    let mut quiet_stderr = false;
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--root-dir requires a directory path".to_owned())?;
                test_root = Some(PathBuf::from(val));
            }
            "--quiet" => quiet_stderr = true,
            "-h" | "--help" => {
                println!(
                    "lud {} — LU Headless User Daemon\n\nOptions:\n  --root-dir <PATH>  Override XDG root directory (isolated testing)\n  --quiet            Log tolud.log only without echoing to stderr\n  -h, --help         Print help",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("lud {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("Unknown option '{other}' (try --help)")),
        }
    }
    Ok(DaemonCliArgs {
        test_root,
        quiet_stderr,
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let uid = match ensure_not_root("lud") {
        Ok(uid) => uid,
        Err(err) => {
            eprintln!("error: {}", err.message);
            if let Some(hint) = err.hint {
                eprintln!("hint:  {hint}");
            }
            return ExitCode::from(1);
        }
    };

    let paths = match cli.test_root {
        Some(ref root) => LuPaths::from_test_root(root),
        None => match LuPaths::resolve() {
            Ok(p) => p,
            Err(err) => {
                eprintln!("error resolving XDG paths: {}", err.message);
                return ExitCode::from(1);
            }
        },
    };

    if cli.test_root.is_none() {
        lu_core::diagnostics::install_crash_and_panic_hooks("lud", &paths, None);
    }

    let listener = match bind_daemon_socket(&paths) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("error: {}", err.message);
            if let Some(hint) = err.hint {
                eprintln!("hint:  {hint}");
            }
            return ExitCode::from(1);
        }
    };

    let state =
        match DaemonState::initialize(paths, uid, !cli.quiet_stderr, cli.test_root.is_some()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("error initializing lud: {}", err.message);
                return ExitCode::from(1);
            }
        };

    state.logger.info(
        "lud",
        &format!(
            "lud {} listening on {} (UID {uid}, PID {}).",
            env!("CARGO_PKG_VERSION"),
            state.paths.daemon_socket_path().display(),
            std::process::id()
        ),
    );

    let sensor_task = tokio::spawn(run_observer_gated_sensor_loop(Arc::clone(&state)));
    let audio_spectrum_task =
        tokio::spawn(run_observer_gated_audio_spectrum_loop(Arc::clone(&state)));
    // Skip system D-Bus inhibitor only when running inside an isolated `--root-dir` test harness.
    let logind_task = if cli.test_root.is_none() {
        Some(tokio::spawn(run_logind_power_guardian(Arc::clone(&state))))
    } else {
        None
    };

    let signal_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut sigint = signal(SignalKind::interrupt()).ok();
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = async { if let Some(s) = &mut sigint { s.recv().await } else { std::future::pending().await } } => {
                signal_state.logger.info("lud", "Received SIGINT; shutting down.");
            }
            _ = async { if let Some(s) = &mut sigterm { s.recv().await } else { std::future::pending().await } } => {
                signal_state.logger.info("lud", "Received SIGTERM; shutting down.");
            }
        }
        signal_state.shutdown_notify.notify_waiters();
    });

    serve_ipc_loop(listener, Arc::clone(&state)).await;

    state.shutdown_hardware();
    cleanup_runtime_files(&state);
    sensor_task.abort();
    audio_spectrum_task.abort();
    if let Some(t) = logind_task {
        t.abort();
    }
    state.logger.info("lud", "Clean shutdown complete.");
    if cli.test_root.is_none() {
        lu_core::diagnostics::mark_clean_process_exit("lud", &state.paths);
    }
    ExitCode::SUCCESS
}
