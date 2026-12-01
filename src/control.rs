//! Control channel between `siyanactl` and `siyana-init`, over libsiyana IPC.
//!
//! Protocol: the client connects to the IPC name (default `siyana-init`),
//! sends one command line (`status`, `start NAME`, `stop NAME`,
//! `restart NAME`, `shutdown`) and closes its sending side. Init replies
//! with text and closes the connection. A reply starting with `error: `
//! means failure.
//!
//! On Linux, IPC names are Unix sockets under `$SIYANA_IPC_DIR` (default
//! `$XDG_RUNTIME_DIR/siyana-ipc`); on Siyana they are kernel IPC endpoints.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use libsiyana::event::{self, Event};
use libsiyana::ipc::{Listener, Stream};
use libsiyana::time::Instant;

use crate::supervisor::{Platform, Supervisor};
use crate::warn;

pub const DEFAULT_NAME: &str = "siyana-init";

/// Max time one client may take to send its command. Init is single
/// threaded, so a slow client stalls supervision for at most this long.
const CLIENT_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REQUEST: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Status,
    Start(String),
    Stop(String),
    Restart(String),
    Shutdown,
}

impl Request {
    pub fn parse(line: &str) -> Result<Request, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["status"] => Ok(Request::Status),
            ["shutdown"] => Ok(Request::Shutdown),
            ["start", name] => Ok(Request::Start(name.to_string())),
            ["stop", name] => Ok(Request::Stop(name.to_string())),
            ["restart", name] => Ok(Request::Restart(name.to_string())),
            [] => Err("empty command".into()),
            _ => Err(format!("unknown command: {}", line.trim())),
        }
    }
}

pub struct Server {
    listener: Listener,
}

impl Server {
    /// Fails with `AlreadyExists` if another init holds the name.
    pub fn bind(name: &str) -> libsiyana::Result<Server> {
        Ok(Server {
            listener: Listener::bind(name)?,
        })
    }

    /// Watch this in `event::wait`; `Readable` means a client is waiting.
    pub fn handle(&self) -> libsiyana::Handle {
        self.listener.handle()
    }

    /// Serve one waiting client. Call when the listener is readable.
    pub fn serve<P: Platform>(&self, sup: &mut Supervisor<P>) {
        let mut stream = match self.listener.accept() {
            Ok(s) => s,
            Err(e) => {
                warn!("control: accept failed: {e}");
                return;
            }
        };
        let line = match read_request(&mut stream, sup) {
            Ok(line) => line,
            Err(e) => {
                warn!("control: {e}");
                return;
            }
        };
        let reply = Request::parse(&line)
            .and_then(|req| execute(req, sup))
            .unwrap_or_else(|e| format!("error: {e}\n"));
        if let Err(e) = stream.write_all(reply.as_bytes()) {
            warn!("control: cannot reply: {e}");
        }
    }
}

/// Read up to the first newline (or end of input), waiting at most
/// `CLIENT_TIMEOUT`. Waiting on the stream also collects init's own
/// events; a shutdown request that arrives meanwhile is applied here, and
/// child exits need nothing (the main loop reaps every iteration).
fn read_request<P: Platform>(
    stream: &mut Stream,
    sup: &mut Supervisor<P>,
) -> Result<String, String> {
    let deadline = Instant::now() + CLIENT_TIMEOUT;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 256];
    while !buf.contains(&b'\n') && buf.len() < MAX_REQUEST {
        let left = deadline.duration_since(Instant::now());
        if left.is_zero() {
            return Err("client timed out".into());
        }
        let events = event::wait(Some(left), &[stream.handle()]).map_err(|e| e.to_string())?;
        let mut readable = false;
        for ev in events {
            match ev {
                Event::Shutdown => sup.begin_shutdown(),
                Event::ChildExited => {}
                Event::Readable(_) => readable = true,
            }
        }
        if readable {
            match stream.read(&mut chunk).map_err(|e| e.to_string())? {
                0 => break,
                n => buf.extend_from_slice(&chunk[..n]),
            }
        }
    }
    String::from_utf8(buf).map_err(|_| "request is not UTF-8".into())
}

fn execute<P: Platform>(req: Request, sup: &mut Supervisor<P>) -> Result<String, String> {
    let now = Instant::now();
    let line = |r: Result<String, String>| r.map(|s| s + "\n");
    match req {
        Request::Status => Ok(sup.status(now)),
        Request::Start(name) => line(sup.start_service(&name)),
        Request::Stop(name) => line(sup.stop_service(&name, now)),
        Request::Restart(name) => line(sup.restart_service(&name, now)),
        Request::Shutdown => {
            sup.begin_shutdown();
            Ok("shutting down\n".into())
        }
    }
}

/// Client side: send one command to the init listening on `name` and
/// return its reply.
pub fn request(name: &str, command: &str) -> libsiyana::Result<String> {
    let mut stream = Stream::connect(name)?;
    stream.write_all(command.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.shutdown_write()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    String::from_utf8(reply).map_err(|_| libsiyana::Error::InvalidUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(Request::parse("status\n"), Ok(Request::Status));
        assert_eq!(
            Request::parse("  stop  logd "),
            Ok(Request::Stop("logd".into()))
        );
        assert_eq!(
            Request::parse("restart a"),
            Ok(Request::Restart("a".into()))
        );
        assert!(Request::parse("").is_err());
        assert!(Request::parse("start").is_err());
        assert!(Request::parse("start a b").is_err());
        assert!(Request::parse("reboot").is_err());
    }
}
