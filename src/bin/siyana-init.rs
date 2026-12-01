//! siyana-init: the first userspace process on Siyana OS.

#![cfg_attr(not(target_os = "linux"), no_std, no_main)]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use libsiyana::event::{self, Event};
use libsiyana::process;
use libsiyana::time::Instant;
use libsiyana::{env, eprintln};
use siyana_service_manager::config::{self, Service};
use siyana_service_manager::control::{self, Server};
use siyana_service_manager::graph::Graph;
use siyana_service_manager::supervisor::{Supervisor, System};
use siyana_service_manager::{error, info, log, warn};

libsiyana::entry!(app_main);

const DEFAULT_CONFIG_DIR: &str = "/etc/siyana/services";

/// Longest the main loop sleeps; bounds how late timers (back-off, stop
/// timeouts) can fire.
const TICK: Duration = Duration::from_millis(100);

const USAGE: &str = "\
usage: siyana-init [--config-dir DIR] [--name NAME]

  --config-dir DIR   service definitions (*.toml), default /etc/siyana/services
  --name NAME        IPC name siyanactl connects to, default siyana-init

A shutdown request (Ctrl-C, or Terminate from another process) stops all
services and exits.";

struct Args {
    config_dir: String,
    name: String,
}

enum Parsed {
    Run(Args),
    Exit(i32),
}

fn parse_args() -> Parsed {
    let mut args = Args {
        config_dir: DEFAULT_CONFIG_DIR.into(),
        name: control::DEFAULT_NAME.into(),
    };
    let argv = env::args();
    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config-dir" | "--name" => {
                let Some(value) = it.next() else {
                    eprintln!("{arg} needs a value");
                    return Parsed::Exit(2);
                };
                if arg == "--name" {
                    args.name = value.clone();
                } else {
                    args.config_dir = value.clone();
                }
            }
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                return Parsed::Exit(0);
            }
            "-V" | "--version" => {
                eprintln!("siyana-init {}", env!("CARGO_PKG_VERSION"));
                return Parsed::Exit(0);
            }
            _ => {
                eprintln!("unknown argument: {arg}\n\n{USAGE}");
                return Parsed::Exit(2);
            }
        }
    }
    Parsed::Run(args)
}

/// Load and order the services. As PID 1, init must never exit, so a bad
/// configuration leaves it running with no services instead.
fn load(dir: &str, is_pid1: bool) -> Option<(Vec<Service>, Graph)> {
    let loaded = config::load_dir(dir)
        .map_err(|e| e.to_string())
        .and_then(|services| match Graph::build(&services) {
            Ok(graph) => Ok((services, graph)),
            Err(e) => Err(e.to_string()),
        });
    match loaded {
        Ok(ok) => Some(ok),
        Err(e) if is_pid1 => {
            error!("{e}; starting no services");
            Some((Vec::new(), Graph::build(&[]).unwrap()))
        }
        Err(e) => {
            error!("{e}");
            None
        }
    }
}

fn app_main() -> i32 {
    log::init();
    let args = match parse_args() {
        Parsed::Run(a) => a,
        Parsed::Exit(code) => return code,
    };

    let pid = process::id();
    let is_pid1 = pid == 1;
    info!(
        "starting (version {}, pid {pid})",
        env!("CARGO_PKG_VERSION")
    );
    // PID 1 inherits orphans automatically; anywhere else (testing on
    // Linux) ask for them so they get reaped like on the real system.
    if !is_pid1 && let Err(e) = process::become_reaper() {
        warn!("cannot become reaper, orphans will not be reaped: {e}");
    }

    let Some((services, graph)) = load(&args.config_dir, is_pid1) else {
        return 1;
    };
    info!(
        "loaded {} service(s) from {}",
        services.len(),
        args.config_dir
    );

    let server = match Server::bind(&args.name) {
        Ok(s) => {
            info!("control endpoint: {}", args.name);
            Some(s)
        }
        Err(e) => {
            warn!("no control endpoint ({}): {e}", args.name);
            None
        }
    };
    let watch: Vec<libsiyana::Handle> = server.iter().map(Server::handle).collect();

    let mut sup = Supervisor::new(System, services, graph);
    loop {
        let now = Instant::now();
        for (pid, status) in process::reap() {
            sup.on_exit(pid, status, now);
        }
        sup.tick(now);
        if sup.is_finished() {
            break;
        }

        let events = event::wait(Some(TICK), &watch).unwrap_or_else(|e| {
            warn!("event wait failed: {e}");
            libsiyana::time::sleep(TICK);
            Vec::new()
        });
        for ev in events {
            match ev {
                Event::Shutdown => sup.begin_shutdown(),
                // Reaped at the top of the loop.
                Event::ChildExited => {}
                Event::Readable(_) => {
                    if let Some(server) = &server {
                        server.serve(&mut sup);
                    }
                }
            }
        }
    }

    // Collect anything left over (e.g. orphans of stopped services).
    process::reap();
    drop(server);
    info!("all services stopped");
    if is_pid1 {
        // PID 1 exiting panics the kernel. Until Siyana has a power-off
        // call, halt here and keep reaping.
        info!("system halted");
        loop {
            process::reap();
            let _ = event::wait(Some(Duration::from_secs(1)), &[]);
        }
    }
    0
}
