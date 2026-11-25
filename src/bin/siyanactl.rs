//! siyanactl: control a running siyana-init.

use std::path::PathBuf;
use std::process::ExitCode;

use siyana_service_manager::control;

const USAGE: &str = "\
usage: siyanactl [--socket PATH] COMMAND

commands:
  status           list services and their state
  start NAME       start a stopped or failed service
  stop NAME        stop a service
  restart NAME     stop, then start a service
  shutdown         stop all services and exit init";

fn main() -> ExitCode {
    let mut socket: Option<PathBuf> = None;
    let mut words = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--socket" => match it.next() {
                Some(p) => socket = Some(p.into()),
                None => {
                    eprintln!("--socket needs a value");
                    return ExitCode::FAILURE;
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => words.push(arg),
        }
    }
    if words.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    let command = words.join(" ");
    if let Err(e) = control::Request::parse(&command) {
        eprintln!("siyanactl: {e}\n\n{USAGE}");
        return ExitCode::FAILURE;
    }

    let socket = socket.unwrap_or_else(control::default_socket_path);
    match control::request(&socket, &command) {
        Ok(reply) if reply.starts_with("error: ") => {
            eprint!("siyanactl: {}", &reply["error: ".len()..]);
            ExitCode::FAILURE
        }
        Ok(reply) => {
            print!("{reply}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!(
                "siyanactl: cannot reach siyana-init at {}: {e}",
                socket.display()
            );
            ExitCode::FAILURE
        }
    }
}
