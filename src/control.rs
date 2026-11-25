//! Control socket between `siyanactl` and `siyana-init`.
//!
//! Protocol: the client sends one command line (`status`, `start NAME`,
//! `stop NAME`, `restart NAME`, `shutdown`), init replies with text and
//! closes the connection. A reply starting with `error: ` means failure.
//!
//! Uses a Unix socket on Linux; on Siyana this becomes the native IPC
//! channel once the kernel has one.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::supervisor::{Platform, Supervisor};
use crate::warn;

pub const SOCKET_ENV: &str = "SIYANA_INIT_SOCKET";

/// `$SIYANA_INIT_SOCKET`, else `$XDG_RUNTIME_DIR/siyana/init.sock` (a normal
/// user session on Linux), else `/run/siyana/init.sock` (the real system).
pub fn default_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os(SOCKET_ENV) {
        return p.into();
    }
    let base =
        std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/run"), PathBuf::from);
    base.join("siyana").join("init.sock")
}

/// Max time one client may take to send its command. Init is single
/// threaded, so a slow client stalls supervision for at most this long.
const CLIENT_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REQUEST: u64 = 1024;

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
    listener: UnixListener,
    path: PathBuf,
}

impl Server {
    pub fn bind(path: &Path) -> io::Result<Server> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // A socket left over from a previous run blocks bind.
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!(
                    "{} is in use; is another siyana-init running?",
                    path.display()
                ),
            ));
        }
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            path: path.to_path_buf(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    /// Handle every pending connection.
    pub fn serve<P: Platform>(&self, sup: &mut Supervisor<P>) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Err(e) = handle(stream, sup) {
                        warn!("control: {e}");
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) => {
                    warn!("control: accept failed: {e}");
                    return;
                }
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn handle<P: Platform>(stream: UnixStream, sup: &mut Supervisor<P>) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_TIMEOUT))?;

    let mut line = String::new();
    BufReader::new((&stream).take(MAX_REQUEST)).read_line(&mut line)?;

    let reply = match Request::parse(&line) {
        Ok(req) => execute(req, sup),
        Err(e) => Err(e),
    };
    let text = match reply {
        Ok(text) => text,
        Err(e) => format!("error: {e}\n"),
    };
    (&stream).write_all(text.as_bytes())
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

/// Client side: send one command and return init's reply.
pub fn request(path: &Path, command: &str) -> io::Result<String> {
    let mut stream = UnixStream::connect(path)?;
    stream.write_all(command.as_bytes())?;
    stream.write_all(b"\n")?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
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
