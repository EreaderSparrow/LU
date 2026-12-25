mod audio_cmds;
mod audio_format;
mod camera_cmds;
mod format;
mod hw_cmds;

use std::env;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use lu_core::doctor::run_doctor;
use lu_core::ensure_not_root;
use lu_core::ipc_wire::{decode_payload, recv_framed_blocking, send_framed_blocking};
use lu_core::memfd_ring::MemfdRingReader;
use lu_core::xdg::LuPaths;
use lu_protocol::doctor::CheckSeverity;
use lu_protocol::error::{LuError, LuErrorCode};
use lu_protocol::ipc::{
    ClientMessage, DaemonMessage, EventPayload, MemfdStreamKind, RequestPayload, ResponsePayload,
};
use lu_protocol::telemetry::{TelemetrySnapshot, TopicMask};

#[derive(Debug)]
struct GlobalOpts {
    json: bool,
    socket_override: Option<PathBuf>,
    root_dir_override: Option<PathBuf>,
    cmd: Command,
}

#[derive(Debug)]
enum Command {
    Ping,
    Status,
    Sensors {
        watch: bool,
        count: Option<usize>,
        interval_ms: Option<u64>,
        use_memfd: bool,
    },
    Doctor {
        fix_udev: bool,
    },
    Lcd(hw_cmds::LcdCliCmd),
    Rgb(hw_cmds::RgbCliCmd),
    Cooling(hw_cmds::CoolingCliCmd),
    Audio(audio_cmds::AudioCliCmd),
    Camera(camera_cmds::CameraCliCmd),
    ConfigShow,
    ConfigSetPollMs(u64),
    ConfigExport(String),
    ConfigImport(String),
    ConfigImportWaom(String),
    Shutdown,
}

fn main() -> ExitCode {
    if let Err(err) = ensure_not_root("luctl") {
        eprintln!("error: {}", err.message);
        if let Some(hint) = err.hint {
            eprintln!("hint:  {hint}");
        }
        return ExitCode::from(1);
    }

    let opts = match parse_cli() {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    match execute(opts) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {}", err.message);
            if let Some(hint) = err.hint {
                eprintln!("hint:  {hint}");
            }
            ExitCode::from(1)
        }
    }
}

fn execute(opts: GlobalOpts) -> Result<ExitCode, LuError> {
    let paths = match &opts.root_dir_override {
        Some(root) => LuPaths::from_test_root(root),
        None => LuPaths::resolve()?,
    };
    let sock_path = opts
        .socket_override
        .clone()
        .unwrap_or_else(|| paths.daemon_socket_path());

    if let Command::Doctor { fix_udev } = opts.cmd {
        if fix_udev {
            hw_cmds::invoke_polkit_udev_fix()?;
        }
        if !sock_path.exists() {
            let report = run_doctor(&paths);
            output_doctor(&report, opts.json);
            return Ok(if report.overall == CheckSeverity::Fail {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            });
        }
    }

    if matches!(
        opts.cmd,
        Command::Camera(camera_cmds::CameraCliCmd::SetupLoopback)
    ) {
        camera_cmds::invoke_polkit_v4l2loopback_setup()?;
    }

    if matches!(opts.cmd, Command::Shutdown) && UnixStream::connect(&sock_path).is_err() {
        if opts.json {
            println!("{{\"shutting_down\":false,\"already_stopped\":true}}");
        } else {
            println!("lud is already stopped.");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let allow_autostart = opts.root_dir_override.is_none()
        && opts.socket_override.is_none()
        && !matches!(opts.cmd, Command::Shutdown);
    let mut stream = connect_daemon(&sock_path, allow_autostart)?;

    match opts.cmd {
        Command::Ping => run_ping_cmd(&mut stream, opts.json)?,
        Command::Status => {
            let (resp, _) = rpc_call(&mut stream, 1, RequestPayload::GetStatus)?;
            if let ResponsePayload::Status(status) = resp {
                if opts.json {
                    print_json(&status);
                } else {
                    format::print_status(&status);
                }
            }
        }
        Command::Sensors {
            watch,
            count,
            interval_ms,
            use_memfd,
        } => {
            run_sensors_cmd(&mut stream, opts.json, watch, count, interval_ms, use_memfd)?;
        }
        Command::Doctor { .. } => {
            let (resp, _) = rpc_call(&mut stream, 1, RequestPayload::RunDoctor)?;
            if let ResponsePayload::Doctor(report) = resp {
                output_doctor(&report, opts.json);
                if report.overall == CheckSeverity::Fail {
                    return Ok(ExitCode::from(1));
                }
            }
        }
        Command::Lcd(sub) => hw_cmds::run_lcd_cmd(&mut stream, opts.json, sub)?,
        Command::Rgb(sub) => hw_cmds::run_rgb_cmd(&mut stream, opts.json, sub)?,
        Command::Cooling(sub) => hw_cmds::run_cooling_cmd(&mut stream, opts.json, sub)?,
        Command::Audio(sub) => audio_cmds::run_audio_cmd(&mut stream, opts.json, sub)?,
        Command::Camera(sub) => camera_cmds::run_camera_cmd(&mut stream, opts.json, sub)?,
        Command::Shutdown => {
            let _ = rpc_call(&mut stream, 1, RequestPayload::ShutdownDaemon)?;
            drop(stream);
            let wait_until = Instant::now() + Duration::from_millis(1_500);
            while sock_path.exists() && Instant::now() < wait_until {
                std::thread::sleep(Duration::from_millis(20));
            }
            if opts.json {
                println!("{{\"shutting_down\":true}}");
            } else {
                println!("lud is shutting down cleanly.");
            }
        }
        other => run_config_cmd(&mut stream, opts.json, other)?,
    }

    Ok(ExitCode::SUCCESS)
}

fn run_ping_cmd(stream: &mut UnixStream, json: bool) -> Result<(), LuError> {
    let t0 = Instant::now();
    let (resp, _) = rpc_call(stream, 1, RequestPayload::Ping)?;
    let rtt_us = t0.elapsed().as_micros();
    if let ResponsePayload::Pong {
        protocol_version,
        server_unix_ms,
    } = resp
    {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "pong": true,
                    "protocol_version": protocol_version,
                    "server_unix_ms": server_unix_ms,
                    "rtt_us": rtt_us,
                })
            );
        } else {
            println!("PONG from lud (protocol v{protocol_version}, RTT: {rtt_us} µs)");
        }
    }
    Ok(())
}

fn run_config_cmd(stream: &mut UnixStream, json: bool, cmd: Command) -> Result<(), LuError> {
    match cmd {
        Command::ConfigShow => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::GetSettings)?;
            if let ResponsePayload::Settings {
                settings,
                recovered_from_backup,
            } = resp
            {
                if json {
                    print_json(&settings);
                } else {
                    format::print_settings(&settings, recovered_from_backup);
                }
            }
        }
        Command::ConfigSetPollMs(ms) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::GetSettings)?;
            if let ResponsePayload::Settings { mut settings, .. } = resp {
                settings.telemetry.sensor_poll_interval_ms = ms;
                let (updated, _) = rpc_call(stream, 2, RequestPayload::UpdateSettings(settings))?;
                if let ResponsePayload::Settings { settings, .. } = updated {
                    if json {
                        print_json(&settings);
                    } else {
                        format::print_settings(&settings, false);
                    }
                }
            }
        }
        Command::ConfigExport(dest_path) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::ExportConfigBundle { dest_path })?;
            if let ResponsePayload::BundleExported(sum) = resp {
                if json {
                    print_json(&sum);
                } else {
                    format::print_bundle_summary("Exported", &sum, None);
                }
            }
        }
        Command::ConfigImport(src_path) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::ImportConfigBundle { src_path })?;
            if let ResponsePayload::BundleImported {
                summary,
                backup_snapshot_path,
            } = resp
            {
                if json {
                    print_json(&summary);
                } else {
                    format::print_bundle_summary(
                        "Imported",
                        &summary,
                        backup_snapshot_path.as_deref(),
                    );
                }
            }
        }
        Command::ConfigImportWaom(src_path) => {
            let (resp, _) = rpc_call(stream, 1, RequestPayload::ImportWaomConfig { src_path })?;
            if let ResponsePayload::WaomImported(sum) = resp {
                if json {
                    print_json(&sum);
                } else {
                    format::print_waom_summary(&sum);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn run_sensors_cmd(
    stream: &mut UnixStream,
    json: bool,
    watch: bool,
    count: Option<usize>,
    interval_ms: Option<u64>,
    use_memfd: bool,
) -> Result<(), LuError> {
    if use_memfd && !watch {
        let (resp, maybe_fd) = rpc_call(
            stream,
            1,
            RequestPayload::OpenMemfdRing {
                kind: MemfdStreamKind::TelemetrySnapshotRing,
            },
        )?;
        let ResponsePayload::MemfdRingOpened(desc) = resp else {
            return Err(LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Unexpected response to OpenMemfdRing",
            ));
        };
        let fd = maybe_fd.ok_or_else(|| {
            LuError::new(
                LuErrorCode::ProtocolMismatch,
                "Daemon did not attach SCM_RIGHTS memfd descriptor",
            )
        })?;
        let reader = MemfdRingReader::attach(fd, &desc)?;
        let mut raw = Vec::new();
        let _ = reader.read_latest(&mut raw).ok_or_else(|| {
            LuError::new(
                LuErrorCode::NotFound,
                "Shared memfd telemetry ring is empty",
            )
        })?;
        let snap: TelemetrySnapshot = decode_payload(&raw)?;
        if json {
            print_json(&snap);
        } else {
            format::print_sensors(&snap, "memfd zero-copy ring");
        }
        return Ok(());
    }

    if !watch {
        let (resp, _) = rpc_call(stream, 1, RequestPayload::GetSensors)?;
        if let ResponsePayload::Sensors(snap) = resp {
            if json {
                print_json(&snap);
            } else {
                format::print_sensors(&snap, "lud.sock RPC");
            }
        }
        return Ok(());
    }

    // Streaming subscription mode (`--watch`) — disables socket read timeout so event-driven wakeups work naturally.
    stream.set_read_timeout(None).map_err(|e| {
        LuError::new(
            LuErrorCode::Internal,
            format!("set_read_timeout failed: {e}"),
        )
    })?;
    let sub = ClientMessage::Subscribe {
        id: 10,
        topics: TopicMask::SENSORS,
        interval_ms,
    };
    send_framed_blocking(stream, &sub, None)?;
    let (ack, _): (DaemonMessage, _) = recv_framed_blocking(stream)?;
    if let DaemonMessage::Response {
        result: Err(err), ..
    } = ack
    {
        return Err(err);
    }

    let mut received = 0_usize;
    loop {
        let (msg, _): (DaemonMessage, _) = recv_framed_blocking(stream)?;
        if let DaemonMessage::Event {
            payload: EventPayload::Sensors(snap),
            ..
        } = msg
        {
            if json {
                print_json(&snap);
            } else {
                if received > 0 {
                    println!();
                }
                format::print_sensors(&snap, "lud.sock event stream");
            }
            received += 1;
            if count.is_some_and(|max| received >= max) {
                break;
            }
        }
    }
    Ok(())
}

fn output_doctor(report: &lu_protocol::doctor::DoctorReport, json: bool) {
    if json {
        print_json(report);
    } else {
        format::print_doctor(report);
    }
}

pub(crate) fn print_json<T: serde::Serialize + ?Sized>(val: &T) {
    if let Ok(s) = serde_json::to_string_pretty(val) {
        println!("{s}");
    }
}

fn connect_daemon(sock_path: &Path, allow_autostart: bool) -> Result<UnixStream, LuError> {
    if let Ok(stream) = UnixStream::connect(sock_path) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        return Ok(stream);
    }

    if allow_autostart && try_autostart_daemon() {
        let deadline = Instant::now() + Duration::from_millis(4_000);
        while Instant::now() < deadline {
            if let Ok(stream) = UnixStream::connect(sock_path) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                return Ok(stream);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    let stream = UnixStream::connect(sock_path).map_err(|e| {
        LuError::with_hint(
            LuErrorCode::NotFound,
            format!("Could not connect to lud at {}: {e}", sock_path.display()),
            "Start the daemon with 'lud' (or 'systemctl --user start lud.service').",
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    Ok(stream)
}

fn try_autostart_daemon() -> bool {
    use std::os::unix::process::CommandExt;
    use std::process::{Command as ProcCmd, Stdio};
    let candidate = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("lud")))
        .filter(|p| p.is_file())
        .or_else(|| {
            let sys = PathBuf::from("/usr/bin/lud");
            sys.is_file().then_some(sys)
        });
    let Some(lud_bin) = candidate else {
        return false;
    };
    ProcCmd::new(lud_bin)
        .arg("--quiet")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

pub(crate) fn rpc_call(
    stream: &mut UnixStream,
    id: u64,
    payload: RequestPayload,
) -> Result<(ResponsePayload, Option<std::os::fd::OwnedFd>), LuError> {
    let req = ClientMessage::Request { id, payload };
    send_framed_blocking(stream, &req, None)?;
    let (msg, maybe_fd): (DaemonMessage, _) = recv_framed_blocking(stream)?;
    match msg {
        DaemonMessage::Response {
            id: resp_id,
            result,
        } if resp_id == id => Ok((result?, maybe_fd)),
        DaemonMessage::Response { result, .. } => Ok((result?, maybe_fd)),
        DaemonMessage::Event { .. } => Err(LuError::new(
            LuErrorCode::ProtocolMismatch,
            "Unexpected asynchronous event before RPC response",
        )),
    }
}

fn parse_cli() -> Result<GlobalOpts, String> {
    let mut json = false;
    let mut socket_override = None;
    let mut root_dir_override = None;
    let mut positional = Vec::new();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--socket" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--socket requires a path".to_owned())?;
                socket_override = Some(PathBuf::from(v));
            }
            "--root-dir" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--root-dir requires a path".to_owned())?;
                root_dir_override = Some(PathBuf::from(v));
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("luctl {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => positional.push(arg),
        }
    }

    if positional.is_empty() {
        print_help();
        std::process::exit(0);
    }

    let cmd = match positional[0].as_str() {
        "ping" => Command::Ping,
        "status" => Command::Status,
        "doctor" => Command::Doctor {
            fix_udev: positional[1..].iter().any(|a| a == "--fix-udev"),
        },
        "shutdown" => Command::Shutdown,
        "sensors" => parse_sensors_sub(&positional[1..])?,
        "lcd" => Command::Lcd(hw_cmds::parse_lcd_sub(&positional[1..])?),
        "rgb" => Command::Rgb(hw_cmds::parse_rgb_sub(&positional[1..])?),
        "cooling" => Command::Cooling(hw_cmds::parse_cooling_sub(&positional[1..])?),
        "audio" => Command::Audio(audio_cmds::parse_audio_sub(&positional[1..])?),
        "camera" => Command::Camera(camera_cmds::parse_camera_sub(&positional[1..])?),
        "config" => parse_config_sub(&positional[1..])?,
        other => return Err(format!("Unknown subcommand '{other}' (try 'luctl --help')")),
    };

    Ok(GlobalOpts {
        json,
        socket_override,
        root_dir_override,
        cmd,
    })
}

fn parse_sensors_sub(rest: &[String]) -> Result<Command, String> {
    let mut watch = false;
    let mut count = None;
    let mut interval_ms = None;
    let mut use_memfd = false;
    let mut idx = 0;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "-w" | "--watch" => watch = true,
            "--memfd" => use_memfd = true,
            "-n" | "--count" => {
                idx += 1;
                let v = rest
                    .get(idx)
                    .ok_or_else(|| "--count requires an integer".to_owned())?;
                count = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("Invalid --count '{v}'"))?,
                );
            }
            "-i" | "--interval-ms" => {
                idx += 1;
                let v = rest
                    .get(idx)
                    .ok_or_else(|| "--interval-ms requires milliseconds".to_owned())?;
                interval_ms = Some(
                    v.parse::<u64>()
                        .map_err(|_| format!("Invalid --interval-ms '{v}'"))?,
                );
            }
            other => return Err(format!("Unknown sensors option '{other}'")),
        }
        idx += 1;
    }
    Ok(Command::Sensors {
        watch,
        count,
        interval_ms,
        use_memfd,
    })
}

fn parse_config_sub(rest: &[String]) -> Result<Command, String> {
    let Some(action) = rest.first().map(String::as_str) else {
        return Err(
            "Missing config action: show | set-poll-ms | export | import | import-waom".to_owned(),
        );
    };
    match action {
        "show" => Ok(Command::ConfigShow),
        "set-poll-ms" => {
            let val = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl config set-poll-ms <100..10000>".to_owned())?
                .parse::<u64>()
                .map_err(|_| "Poll interval must be an integer in milliseconds".to_owned())?;
            Ok(Command::ConfigSetPollMs(val))
        }
        "export" => {
            let path = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl config export <dest.lucfg.zst>".to_owned())?;
            Ok(Command::ConfigExport(path.clone()))
        }
        "import" => {
            let path = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl config import <src.lucfg.zst>".to_owned())?;
            Ok(Command::ConfigImport(path.clone()))
        }
        "import-waom" => {
            let path = rest
                .get(1)
                .ok_or_else(|| "Usage: luctl config import-waom <src.waomcfg.json>".to_owned())?;
            Ok(Command::ConfigImportWaom(path.clone()))
        }
        other => Err(format!("Unknown config action '{other}'")),
    }
}

fn print_help() {
    println!(
        "luctl {} — LU (Linux Utility) CLI Controller

Usage:
  luctl [GLOBAL OPTIONS] <COMMAND>

Global Options:
  --json                 Emit machine-readable JSON output
  --socket <PATH>        Override lud.sock path
  --root-dir <PATH>      Override XDG base root directory
  -h, --help             Show this help
  -V, --version          Show version

Commands:
  ping                   Measure round-trip IPC latency to lud
  status                 Display lud PID, RSS memory, uptime, and inhibitor status
  sensors [OPTS]         Read live CPU, GPU, DDR5, NVMe, and fan telemetry
    -w, --watch          Stream observer-gated live sensor updates
    -i, --interval-ms N  Request custom watch interval (100..10000 ms)
    -n, --count N        Stop after N watch samples
    --memfd              Read zero-copy telemetry directly via SCM_RIGHTS memfd ring
  doctor [--fix-udev]    Audit rootless udev permissions (or install 99-lu-hardware.rules)
  lcd <SUBCOMMAND>       Control AIO LCD Studio (list|status|connect|presets|apply|test-pattern|preview-dump|blank|stop)
  rgb <SUBCOMMAND>       Control OpenRGB v5 lighting (status|devices|profiles|set|apply|resize-zone|enable-device|lights-out)
  cooling <SUBCOMMAND>   Inspect/configure PWM fan curves (status|set-mode)
  audio <SUBCOMMAND>     Control PipeWire 10-band EQ, LU Virtual Mic DSP & RVC AI Voice
  camera <SUBCOMMAND>    Control V4L2 Camera Studio, Anker Focus-Lock Guardian & LU Virtual Camera
  config show            Display active XDG settings.toml
  config set-poll-ms N   Atomically update sensor poll interval in lud
  config export <FILE>   Export verified .lucfg.zst configuration bundle
  config import <FILE>   Restore .lucfg.zst bundle (creates pre-restore backup)
  config import-waom <F> Import Windows WAOM .waomcfg.json presets
  shutdown               Stop lud cleanly",
        env!("CARGO_PKG_VERSION")
    );
}
