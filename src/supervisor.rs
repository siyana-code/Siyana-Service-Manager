//! The service state machine: start in dependency order, restart on
//! failure with back-off, stop in reverse dependency order.
//!
//! ```text
//!            deps ready            exits, restart wanted
//! Waiting ───────────────▶ Running ─────────────────────▶ Backoff ──▶ Waiting
//!                            │  ╲ exits, no restart / gave up
//!                    stop    │   ╲──────────────────────▶ Stopped | Failed
//!                            ▼                             (oneshot ok: Done)
//!                         Stopping ──── exits ──────────▶ Stopped (or Waiting on restart)
//! ```
//!
//! The supervisor never calls the OS directly; it goes through [`Platform`],
//! so tests can drive it with a fake clock and fake processes.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use libsiyana::process::{self, Command, ExitStatus, Pid, Signal, Stdio};
use libsiyana::time::Instant;

use crate::config::{Kind, Restart, STABLE_RUN, Service};
use crate::graph::Graph;
use crate::{info, warn};

pub trait Platform {
    fn spawn(&mut self, svc: &Service) -> libsiyana::Result<Pid>;
    /// Signal the service's whole process group.
    fn signal(&mut self, pid: Pid, sig: Signal) -> libsiyana::Result<()>;
}

/// The real OS, through `libsiyana`.
pub struct System;

impl Platform for System {
    /// Each service runs in its own process group, so stopping it also
    /// stops anything it started. stdout/stderr are shared with init.
    fn spawn(&mut self, svc: &Service) -> libsiyana::Result<Pid> {
        let mut cmd = Command::new(&svc.exec[0]);
        cmd.args(&svc.exec[1..])
            .envs(&svc.env)
            .stdin(Stdio::Null)
            .new_process_group(true);
        if let Some(dir) = &svc.working_dir {
            cmd.current_dir(dir);
        }
        cmd.spawn()
    }

    fn signal(&mut self, pid: Pid, sig: Signal) -> libsiyana::Result<()> {
        process::kill_group(pid, sig)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterStop {
    Stay,
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Wanted, waiting for dependencies.
    Waiting,
    Running {
        pid: Pid,
        since: Instant,
    },
    /// Asked to stop (Terminate); forced (Kill) at `deadline`.
    Stopping {
        pid: Pid,
        deadline: Instant,
        killed: bool,
        then: AfterStop,
    },
    /// Waiting before a restart.
    Backoff {
        until: Instant,
    },
    /// Oneshot that finished successfully.
    Done,
    Stopped,
    Failed(String),
}

#[derive(Debug)]
pub struct Unit {
    pub service: Service,
    pub state: State,
    /// Consecutive failures since the last stable run.
    failures: u32,
    /// Total restarts, for status output.
    pub restarts: u32,
}

impl Unit {
    /// Dependents may start once this is true.
    fn is_ready(&self) -> bool {
        match self.service.kind {
            Kind::Daemon => matches!(self.state, State::Running { .. }),
            Kind::Oneshot => self.state == State::Done,
        }
    }

    fn is_alive(&self) -> bool {
        matches!(self.state, State::Running { .. } | State::Stopping { .. })
    }

    pub fn pid(&self) -> Option<Pid> {
        match self.state {
            State::Running { pid, .. } | State::Stopping { pid, .. } => Some(pid),
            _ => None,
        }
    }
}

pub struct Supervisor<P: Platform> {
    platform: P,
    units: Vec<Unit>,
    graph: Graph,
    shutting_down: bool,
}

impl<P: Platform> Supervisor<P> {
    pub fn new(platform: P, services: Vec<Service>, graph: Graph) -> Self {
        let units = services
            .into_iter()
            .map(|service| Unit {
                state: if service.enabled {
                    State::Waiting
                } else {
                    State::Stopped
                },
                service,
                failures: 0,
                restarts: 0,
            })
            .collect();
        Supervisor {
            platform,
            units,
            graph,
            shutting_down: false,
        }
    }

    pub fn units(&self) -> &[Unit] {
        &self.units
    }

    pub fn shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// True once shutdown has been requested and every service has exited.
    pub fn is_finished(&self) -> bool {
        self.shutting_down && !self.units.iter().any(Unit::is_alive)
    }

    /// Names of `i`'s dependencies that are not ready yet.
    pub fn unready_deps(&self, i: usize) -> Vec<&str> {
        self.graph.deps[i]
            .iter()
            .filter(|&&d| !self.units[d].is_ready())
            .map(|&d| self.units[d].service.name.as_str())
            .collect()
    }

    fn find(&self, name: &str) -> Result<usize, String> {
        self.units
            .iter()
            .position(|u| u.service.name == name)
            .ok_or_else(|| format!("no such service: {name}"))
    }

    /// A process exited. Returns false if it was not one of our services
    /// (an orphan we reaped).
    pub fn on_exit(&mut self, pid: Pid, status: ExitStatus, now: Instant) -> bool {
        let Some(i) = self.units.iter().position(|u| u.pid() == Some(pid)) else {
            return false;
        };
        let shutting_down = self.shutting_down;
        let unit = &mut self.units[i];
        let name = unit.service.name.clone();

        unit.state = match unit.state {
            State::Stopping { then, .. } => {
                info!("{name}: stopped ({status})");
                if then == AfterStop::Restart && !shutting_down {
                    unit.failures = 0;
                    unit.restarts += 1;
                    State::Waiting
                } else {
                    State::Stopped
                }
            }
            State::Running { since, .. } => {
                if now.duration_since(since) >= STABLE_RUN {
                    unit.failures = 0;
                }
                let ok = status.success();
                let restart = !shutting_down
                    && match unit.service.restart {
                        Restart::Never => false,
                        Restart::OnFailure => !ok,
                        Restart::Always => !(ok && unit.service.kind == Kind::Oneshot),
                    };
                if ok && unit.service.kind == Kind::Oneshot {
                    info!("{name}: finished");
                    unit.failures = 0;
                    State::Done
                } else if !restart {
                    if ok {
                        info!("{name}: {status}");
                        State::Stopped
                    } else {
                        warn!("{name}: {status}");
                        State::Failed(status.to_string())
                    }
                } else if unit.failures >= unit.service.max_restarts {
                    warn!(
                        "{name}: {status}; giving up after {} restarts",
                        unit.failures
                    );
                    State::Failed(format!(
                        "{status}; gave up after {} restarts",
                        unit.failures
                    ))
                } else {
                    unit.failures += 1;
                    let delay = unit.service.restart_delay(unit.failures);
                    warn!("{name}: {status}; restarting in {} ms", delay.as_millis());
                    State::Backoff { until: now + delay }
                }
            }
            _ => unreachable!("only Running and Stopping units have a pid"),
        };
        true
    }

    /// Advance timers and start whatever is ready. Call after `on_exit`.
    pub fn tick(&mut self, now: Instant) {
        if self.shutting_down {
            self.tick_shutdown(now);
            return;
        }

        for i in 0..self.units.len() {
            if let State::Stopping { .. } = self.units[i].state {
                self.enforce_stop_deadline(i, now);
            }
            if let State::Backoff { until } = self.units[i].state
                && now >= until
            {
                self.units[i].restarts += 1;
                self.units[i].state = State::Waiting;
            }
        }

        // One pass in start order is enough: a daemon is ready as soon as it
        // is spawned, so its dependents can start in the same pass.
        for k in 0..self.graph.start_order.len() {
            let i = self.graph.start_order[k];
            if self.units[i].state == State::Waiting && self.unready_deps(i).is_empty() {
                self.start(i, now);
            }
        }
    }

    fn start(&mut self, i: usize, now: Instant) {
        let unit = &mut self.units[i];
        match self.platform.spawn(&unit.service) {
            Ok(pid) => {
                info!("{}: started (pid {pid})", unit.service.name);
                unit.state = State::Running { pid, since: now };
            }
            Err(e) => {
                // Retrying will not fix a missing or non-executable program.
                warn!(
                    "{}: cannot start {:?}: {e}",
                    unit.service.name, unit.service.exec[0]
                );
                unit.state = State::Failed(format!("cannot start: {e}"));
            }
        }
    }

    fn begin_stop(&mut self, i: usize, now: Instant, then: AfterStop) {
        let unit = &mut self.units[i];
        let State::Running { pid, .. } = unit.state else {
            return;
        };
        info!("{}: stopping (pid {pid})", unit.service.name);
        let _ = self.platform.signal(pid, Signal::Terminate);
        unit.state = State::Stopping {
            pid,
            deadline: now + unit.service.stop_timeout(),
            killed: false,
            then,
        };
    }

    fn enforce_stop_deadline(&mut self, i: usize, now: Instant) {
        let unit = &mut self.units[i];
        if let State::Stopping {
            pid,
            deadline,
            ref mut killed,
            ..
        } = unit.state
            && !*killed
            && now >= deadline
        {
            warn!("{}: did not stop in time, killing", unit.service.name);
            let _ = self.platform.signal(pid, Signal::Kill);
            *killed = true;
        }
    }

    /// Stop everything, dependents before their dependencies.
    pub fn begin_shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        info!("shutting down");
        self.shutting_down = true;
        for unit in &mut self.units {
            if matches!(unit.state, State::Waiting | State::Backoff { .. }) {
                unit.state = State::Stopped;
            }
        }
    }

    fn tick_shutdown(&mut self, now: Instant) {
        for i in 0..self.units.len() {
            match self.units[i].state {
                State::Running { .. } => {
                    let dependents_alive = self.graph.dependents[i]
                        .iter()
                        .any(|&d| self.units[d].is_alive());
                    if !dependents_alive {
                        self.begin_stop(i, now, AfterStop::Stay);
                    }
                }
                State::Stopping { .. } => self.enforce_stop_deadline(i, now),
                _ => {}
            }
        }
    }

    // ---- control commands ----

    pub fn start_service(&mut self, name: &str) -> Result<String, String> {
        self.refuse_during_shutdown()?;
        let i = self.find(name)?;
        let unit = &mut self.units[i];
        match unit.state {
            State::Running { .. } | State::Done => Ok(format!("{name} is already running")),
            State::Stopping { .. } => Err(format!("{name} is stopping; try again shortly")),
            State::Waiting | State::Backoff { .. } => Ok(format!("{name} is already starting")),
            State::Stopped | State::Failed(_) => {
                unit.failures = 0;
                unit.state = State::Waiting;
                Ok(format!("starting {name}"))
            }
        }
    }

    pub fn stop_service(&mut self, name: &str, now: Instant) -> Result<String, String> {
        self.refuse_during_shutdown()?;
        let i = self.find(name)?;
        match self.units[i].state {
            State::Running { .. } => {
                self.begin_stop(i, now, AfterStop::Stay);
                Ok(format!("stopping {name}"))
            }
            State::Stopping { ref mut then, .. } => {
                *then = AfterStop::Stay;
                Ok(format!("{name} is already stopping"))
            }
            State::Waiting | State::Backoff { .. } | State::Done | State::Failed(_) => {
                self.units[i].state = State::Stopped;
                Ok(format!("stopped {name}"))
            }
            State::Stopped => Ok(format!("{name} is not running")),
        }
    }

    pub fn restart_service(&mut self, name: &str, now: Instant) -> Result<String, String> {
        self.refuse_during_shutdown()?;
        let i = self.find(name)?;
        match self.units[i].state {
            State::Running { .. } => {
                self.begin_stop(i, now, AfterStop::Restart);
                Ok(format!("restarting {name}"))
            }
            State::Stopping { ref mut then, .. } => {
                *then = AfterStop::Restart;
                Ok(format!("restarting {name}"))
            }
            _ => {
                self.units[i].failures = 0;
                self.units[i].state = State::Waiting;
                Ok(format!("starting {name}"))
            }
        }
    }

    fn refuse_during_shutdown(&self) -> Result<(), String> {
        if self.shutting_down {
            Err("system is shutting down".into())
        } else {
            Ok(())
        }
    }

    /// Human-readable status table.
    pub fn status(&self, now: Instant) -> String {
        let mut out = format!(
            "{:<20} {:<8} {:<8} {:<9} STATE\n",
            "NAME", "KIND", "PID", "RESTARTS"
        );
        for (i, u) in self.units.iter().enumerate() {
            let kind = match u.service.kind {
                Kind::Daemon => "daemon",
                Kind::Oneshot => "oneshot",
            };
            let pid = u.pid().map_or("-".to_string(), |p| p.to_string());
            let state = match &u.state {
                State::Waiting => {
                    let deps = self.unready_deps(i);
                    if deps.is_empty() {
                        "starting".to_string()
                    } else {
                        format!("waiting for {}", deps.join(", "))
                    }
                }
                State::Running { since, .. } => format!("running ({})", fmt_duration(now - *since)),
                State::Stopping { .. } => "stopping".to_string(),
                State::Backoff { until } => {
                    format!("restarting in {}", fmt_duration(until.duration_since(now)))
                }
                State::Done => "done".to_string(),
                State::Stopped => "stopped".to_string(),
                State::Failed(why) => format!("failed: {why}"),
            };
            out += &format!(
                "{:<20} {kind:<8} {pid:<8} {:<9} {state}\n",
                u.service.name, u.restarts
            );
        }
        out
    }
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0 => format!("{}ms", d.as_millis()),
        1..60 => format!("{s}s"),
        60..3600 => format!("{}m{}s", s / 60, s % 60),
        _ => format!("{}h{}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Fake OS: hands out pids, records signals, never fails unless told.
    #[derive(Default)]
    struct Fake {
        next_pid: Pid,
        running: HashMap<String, Pid>,
        signals: Vec<(Pid, Signal)>,
        missing: Vec<String>,
    }

    impl Platform for Fake {
        fn spawn(&mut self, svc: &Service) -> libsiyana::Result<Pid> {
            if self.missing.contains(&svc.name) {
                return Err(libsiyana::Error::NotFound);
            }
            self.next_pid += 1;
            self.running.insert(svc.name.clone(), self.next_pid + 100);
            Ok(self.next_pid + 100)
        }
        fn signal(&mut self, pid: Pid, sig: Signal) -> libsiyana::Result<()> {
            self.signals.push((pid, sig));
            Ok(())
        }
    }

    fn svc(name: &str, extra: &str) -> Service {
        Service::parse(&format!("exec = [\"/bin/x\"]\n{extra}"), name).unwrap()
    }

    fn sup(services: Vec<Service>) -> Supervisor<Fake> {
        let graph = Graph::build(&services).unwrap();
        Supervisor::new(Fake::default(), services, graph)
    }

    fn state(s: &Supervisor<Fake>, name: &str) -> State {
        s.units
            .iter()
            .find(|u| u.service.name == name)
            .unwrap()
            .state
            .clone()
    }

    fn pid(s: &Supervisor<Fake>, name: &str) -> Pid {
        s.platform.running[name]
    }

    #[test]
    fn starts_in_dependency_order_and_waits_for_oneshots() {
        let t = Instant::now();
        let mut s = sup(vec![
            svc("app", "requires = [\"mount\", \"logd\"]"),
            svc("logd", ""),
            svc("mount", "kind = \"oneshot\""),
        ]);
        s.tick(t);
        assert!(matches!(state(&s, "logd"), State::Running { .. }));
        assert!(matches!(state(&s, "mount"), State::Running { .. }));
        assert_eq!(state(&s, "app"), State::Waiting);
        assert!(s.status(t).contains("waiting for mount"));

        assert!(s.on_exit(pid(&s, "mount"), ExitStatus::Code(0), t));
        assert_eq!(state(&s, "mount"), State::Done);
        s.tick(t);
        assert!(matches!(state(&s, "app"), State::Running { .. }));
    }

    #[test]
    fn disabled_services_do_not_start() {
        let t = Instant::now();
        let mut s = sup(vec![svc("a", "enabled = false")]);
        s.tick(t);
        assert_eq!(state(&s, "a"), State::Stopped);
        s.start_service("a").unwrap();
        s.tick(t);
        assert!(matches!(state(&s, "a"), State::Running { .. }));
    }

    #[test]
    fn restarts_with_backoff_then_gives_up() {
        let t = Instant::now();
        let mut s = sup(vec![svc("a", "max_restarts = 2\nrestart_delay_ms = 100")]);
        s.tick(t);

        s.on_exit(pid(&s, "a"), ExitStatus::Code(1), t);
        assert_eq!(
            state(&s, "a"),
            State::Backoff {
                until: t + Duration::from_millis(100)
            }
        );
        s.tick(t + Duration::from_millis(50));
        assert!(matches!(state(&s, "a"), State::Backoff { .. }));

        let t2 = t + Duration::from_millis(100);
        s.tick(t2);
        assert!(matches!(state(&s, "a"), State::Running { .. }));
        s.on_exit(pid(&s, "a"), ExitStatus::Crashed, t2);
        assert_eq!(
            state(&s, "a"),
            State::Backoff {
                until: t2 + Duration::from_millis(200)
            }
        );

        let t3 = t2 + Duration::from_millis(200);
        s.tick(t3);
        s.on_exit(pid(&s, "a"), ExitStatus::Code(1), t3);
        assert!(matches!(state(&s, "a"), State::Failed(ref why) if why.contains("gave up")));
        assert_eq!(s.units[0].restarts, 2);
    }

    #[test]
    fn stable_run_resets_failure_count() {
        let t = Instant::now();
        let mut s = sup(vec![svc("a", "max_restarts = 1\nrestart_delay_ms = 1")]);
        s.tick(t);
        let mut now = t;
        for _ in 0..5 {
            now = now + STABLE_RUN;
            s.on_exit(pid(&s, "a"), ExitStatus::Code(1), now);
            assert!(matches!(state(&s, "a"), State::Backoff { .. }));
            now = now + Duration::from_millis(1);
            s.tick(now);
        }
    }

    #[test]
    fn restart_policies() {
        let t = Instant::now();
        let mut s = sup(vec![
            svc("never", "restart = \"never\""),
            svc("onfail", ""),
            svc("always", "restart = \"always\""),
        ]);
        s.tick(t);
        for name in ["never", "onfail", "always"] {
            s.on_exit(pid(&s, name), ExitStatus::Code(0), t);
        }
        assert_eq!(state(&s, "never"), State::Stopped);
        assert_eq!(state(&s, "onfail"), State::Stopped);
        assert!(matches!(state(&s, "always"), State::Backoff { .. }));
    }

    #[test]
    fn missing_program_fails_without_retry() {
        let t = Instant::now();
        let mut s = sup(vec![svc("a", ""), svc("b", "requires = [\"a\"]")]);
        s.platform.missing.push("a".into());
        s.tick(t);
        assert!(matches!(state(&s, "a"), State::Failed(_)));
        assert_eq!(state(&s, "b"), State::Waiting);
    }

    #[test]
    fn shutdown_stops_dependents_first_and_kills_after_timeout() {
        let t = Instant::now();
        let mut s = sup(vec![
            svc("base", ""),
            svc("mid", "requires = [\"base\"]"),
            svc("top", "requires = [\"mid\"]\nstop_timeout_ms = 1000"),
        ]);
        s.tick(t);
        let (base, mid, top) = (pid(&s, "base"), pid(&s, "mid"), pid(&s, "top"));

        s.begin_shutdown();
        s.tick(t);
        assert_eq!(s.platform.signals, [(top, Signal::Terminate)]);

        s.tick(t + Duration::from_millis(1000));
        assert_eq!(s.platform.signals.last(), Some(&(top, Signal::Kill)));
        s.on_exit(top, ExitStatus::Killed, t);
        s.tick(t);
        assert_eq!(s.platform.signals.last(), Some(&(mid, Signal::Terminate)));

        s.on_exit(mid, ExitStatus::Code(0), t);
        s.tick(t);
        assert_eq!(s.platform.signals.last(), Some(&(base, Signal::Terminate)));
        assert!(!s.is_finished());
        s.on_exit(base, ExitStatus::Code(0), t);
        assert!(s.is_finished());
        assert!(s.start_service("base").is_err());
    }

    #[test]
    fn stop_and_restart_commands() {
        let t = Instant::now();
        let mut s = sup(vec![svc("a", "")]);
        s.tick(t);
        let first = pid(&s, "a");

        s.restart_service("a", t).unwrap();
        s.on_exit(first, ExitStatus::Killed, t);
        s.tick(t);
        assert!(matches!(state(&s, "a"), State::Running { pid, .. } if pid != first));

        let second = pid(&s, "a");
        s.stop_service("a", t).unwrap();
        s.on_exit(second, ExitStatus::Killed, t);
        s.tick(t);
        assert_eq!(state(&s, "a"), State::Stopped);
        assert!(s.stop_service("nope", t).is_err());
    }

    #[test]
    fn unknown_pid_is_an_orphan() {
        let mut s = sup(vec![svc("a", "")]);
        assert!(!s.on_exit(9999, ExitStatus::Code(0), Instant::now()));
    }
}
