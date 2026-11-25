//! siyana-init: the first userspace process on Siyana OS.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use siyana_service_manager::config::{self, Service};
use siyana_service_manager::control::{self, Server};
use siyana_service_manager::graph::Graph;
use siyana_service_manager::supervisor::{Supervisor, System};
use siyana_service_manager::{error, info, log, sys, warn};

const DEFAULT_CONFIG_DIR: &str = "/etc/siyana/services";

/// Longest the main loop sleeps; bounds how late timers (back-off, stop
/// timeouts) can fire.
const TICK: Duration = Duration::from_millis(100);

const USAGE: &str = "\
usage: siyana-init [--config-dir DIR] [--socket PATH]

  --config-dir DIR   service definitions (*.toml), default /etc/siyana/services
  --socket PATH      control socket for siyanactl
                     default $SIYANA_INIT_SOCKET, $XDG_RUNTIME_DIR/siyana/init.sock,
                     or /run/siyana/init.sock

SIGTERM or SIGINT (Ctrl-C) stops all services and exits.";

struct Args {
    config_dir: PathBuf,
    socket: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        config_dir: DEFAULT_CONFIG_DIR.into(),
        socket: control::default_socket_path(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config-dir" => {
                args.config_dir = it.next().ok_or("--config-dir needs a value")?.into()
            }
            "--socket" => args.socket = it.next().ok_or("--socket needs a value")?.into(),
            "-h" | "--help" => return Err(USAGE.into()),
            "-V" | "--version" => return Err(format!("siyana-init {}", env!("CARGO_PKG_VERSION"))),
            _ => return Err(format!("unknown argument: {arg}\n\n{USAGE}")),
        }
    }
    Ok(args)
}

/// Load and order the services. As PID 1, init must never exit, so a bad
/// configuration leaves it running with no services instead.
fn load(dir: &std::path::Path, is_pid1: bool) -> Result<(Vec<Service>, Graph), ExitCode> {
    let loaded = config::load_dir(dir)
        .map_err(|e| e.to_string())
        .and_then(|services| match Graph::build(&services) {
            Ok(graph) => Ok((services, graph)),
            Err(e) => Err(e.to_string()),
        });
    match loaded {
        Ok(ok) => Ok(ok),
        Err(e) if is_pid1 => {
            error!("{e}; starting no services");
            Ok((Vec::new(), Graph::build(&[]).unwrap()))
        }
        Err(e) => {
            error!("{e}");
            Err(ExitCode::FAILURE)
        }
    }
}

fn main() -> ExitCode {
    log::init();
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return if msg.starts_with("usage") || msg.starts_with("siyana-init ") {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };

    let is_pid1 = sys::getpid() == 1;
    info!(
        "starting (version {}, pid {})",
        env!("CARGO_PKG_VERSION"),
        sys::getpid()
    );
    if !is_pid1 && let Err(e) = sys::become_subreaper() {
        warn!("cannot become subreaper, orphans will not be reaped: {e}");
    }
    if let Err(e) = sys::install_signal_handlers() {
        error!("cannot install signal handlers: {e}");
        return ExitCode::FAILURE;
    }

    let (services, graph) = match load(&args.config_dir, is_pid1) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    info!(
        "loaded {} service(s) from {}",
        services.len(),
        args.config_dir.display()
    );

    let server = match Server::bind(&args.socket) {
        Ok(s) => {
            info!("control socket at {}", args.socket.display());
            Some(s)
        }
        Err(e) => {
            warn!("no control socket ({}): {e}", args.socket.display());
            None
        }
    };

    let mut sup = Supervisor::new(System, services, graph);
    loop {
        if sys::take_shutdown_request() {
            sup.begin_shutdown();
        }
        let now = Instant::now();
        for (pid, status) in sys::reap() {
            sup.on_exit(pid, status, now);
        }
        if let Some(server) = &server {
            server.serve(&mut sup);
        }
        sup.tick(Instant::now());

        if sup.is_finished() {
            break;
        }
        sys::wait_readable(server.as_ref().map(Server::fd), TICK);
    }

    // Reap anything left over (e.g. orphans of stopped services).
    sys::reap();
    info!("all services stopped");
    if is_pid1 {
        // PID 1 exiting panics the kernel. Until Siyana has a power-off
        // system call, halt here and keep reaping.
        info!("system halted");
        drop(server);
        loop {
            sys::reap();
            sys::wait_readable(None, Duration::from_secs(1));
        }
    }
    ExitCode::SUCCESS
}
