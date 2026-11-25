//! Linux backend, so init can be developed and tested on Ubuntu today.

use std::io;
use std::os::fd::RawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{ExitStatus, Pid, Signal};
use crate::config::Service;

/// Start a service in its own process group, so stopping it also stops
/// any children it forked. stdout/stderr are inherited from init.
pub fn spawn(svc: &Service) -> io::Result<Pid> {
    let mut cmd = Command::new(&svc.exec[0]);
    cmd.args(&svc.exec[1..])
        .envs(&svc.env)
        .stdin(Stdio::null())
        .process_group(0);
    if let Some(dir) = &svc.working_dir {
        cmd.current_dir(dir);
    }
    // Dropping the Child neither waits nor kills; init reaps by pid in `reap`.
    let child = cmd.spawn()?;
    Ok(child.id() as Pid)
}

/// Signal a service's whole process group.
pub fn signal(pid: Pid, sig: Signal) -> io::Result<()> {
    let signo = match sig {
        Signal::Terminate => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: plain syscall; a negative pid targets the process group.
    if unsafe { libc::kill(-pid, signo) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Collect every child that has exited, including orphans re-parented to us.
pub fn reap() -> Vec<(Pid, ExitStatus)> {
    let mut exited = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: plain syscall with a valid out-pointer.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            return exited;
        }
        let status = if libc::WIFEXITED(status) {
            ExitStatus::Code(libc::WEXITSTATUS(status))
        } else if libc::WIFSIGNALED(status) {
            ExitStatus::Signaled(libc::WTERMSIG(status))
        } else {
            continue;
        };
        exited.push((pid, status));
    }
}

pub fn getpid() -> Pid {
    std::process::id() as Pid
}

/// When not running as PID 1, ask Linux to re-parent orphaned descendants to
/// us instead of to the real init, so we can reap them like PID 1 would.
pub fn become_subreaper() -> io::Result<()> {
    // SAFETY: plain syscall with integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_shutdown_signal(_: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

extern "C" fn on_child_signal(_: libc::c_int) {
    // Nothing to do: the signal interrupts `wait_readable` so the main loop
    // reaps promptly.
}

/// SIGTERM/SIGINT request shutdown; SIGCHLD wakes the main loop.
pub fn install_signal_handlers() -> io::Result<()> {
    let handlers: [(libc::c_int, extern "C" fn(libc::c_int)); 3] = [
        (libc::SIGTERM, on_shutdown_signal),
        (libc::SIGINT, on_shutdown_signal),
        (libc::SIGCHLD, on_child_signal),
    ];
    for (signo, handler) in handlers {
        // SAFETY: the handlers only touch an atomic, which is signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler as usize;
            action.sa_flags = libc::SA_NOCLDSTOP;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signo, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// True once if SIGTERM or SIGINT arrived since the last call.
pub fn take_shutdown_request() -> bool {
    SHUTDOWN_REQUESTED.swap(false, Ordering::SeqCst)
}

/// Sleep until `fd` is readable, a signal arrives, or `timeout` passes.
pub fn wait_readable(fd: Option<RawFd>, timeout: Duration) {
    let mut pfd = libc::pollfd {
        fd: fd.unwrap_or(-1),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: one valid pollfd; fd -1 is ignored by poll.
    unsafe { libc::poll(&mut pfd, 1, ms) };
}
