//! siyanactl: control a running siyana-init.

#![cfg_attr(not(target_os = "linux"), no_std, no_main)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use libsiyana::{env, eprint, eprintln, print, println};
use siyana_service_manager::control;

libsiyana::entry!(app_main);

const USAGE: &str = "\
usage: siyanactl [--name NAME] COMMAND

commands:
  status           list services and their state
  start NAME       start a stopped or failed service
  stop NAME        stop a service
  restart NAME     stop, then start a service
  shutdown         stop all services and exit init

--name NAME is the IPC name of the init to talk to (default siyana-init).";

fn app_main() -> i32 {
    let mut name = String::from(control::DEFAULT_NAME);
    let mut words: Vec<String> = Vec::new();
    let argv = env::args();
    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--name" => match it.next() {
                Some(n) => name = n.clone(),
                None => {
                    eprintln!("--name needs a value");
                    return 2;
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            _ => words.push(arg.clone()),
        }
    }
    if words.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let command = words.join(" ");
    if let Err(e) = control::Request::parse(&command) {
        eprintln!("siyanactl: {e}\n\n{USAGE}");
        return 2;
    }

    match control::request(&name, &command) {
        Ok(reply) => match reply.strip_prefix("error: ") {
            Some(msg) => {
                eprint!("siyanactl: {msg}");
                1
            }
            None => {
                print!("{reply}");
                0
            }
        },
        Err(e) => {
            eprintln!("siyanactl: cannot reach siyana-init at {name:?}: {e}");
            1
        }
    }
}
