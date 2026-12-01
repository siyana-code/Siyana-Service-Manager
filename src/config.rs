//! Service definitions: one TOML file per service.
//!
//! ```toml
//! # /etc/siyana/services/logd.toml
//! description = "System logging daemon"
//! exec = ["/bin/siyana-logd", "--foreground"]
//! requires = ["devd"]
//! restart = "on-failure"
//! ```
//!
//! The service name is the file name without `.toml`, unless `name` is set.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use libsiyana::fs::{self, FileType};
use serde::Deserialize;

/// How long a service must stay up before its failure counter resets.
pub const STABLE_RUN: Duration = Duration::from_secs(10);

/// Upper bound for the restart back-off delay.
pub const MAX_RESTART_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Long-running process. Ready while it is running.
    #[default]
    Daemon,
    /// Runs once to completion (e.g. mounting a filesystem). Ready once it
    /// has exited successfully.
    Oneshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    Never,
    #[default]
    OnFailure,
    Always,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Program and arguments. No shell is involved.
    pub exec: Vec<String>,
    #[serde(default)]
    pub kind: Kind,
    /// Services that must be ready before this one starts.
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub restart: Restart,
    /// First restart delay; doubles on each consecutive failure.
    #[serde(default = "default_restart_delay_ms")]
    pub restart_delay_ms: u64,
    /// Consecutive failures allowed before init gives up on the service.
    #[serde(default = "default_max_restarts")]
    pub max_restarts: u32,
    /// Time between asking a service to stop (Terminate) and forcing it (Kill).
    #[serde(default = "default_stop_timeout_ms")]
    pub stop_timeout_ms: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub working_dir: Option<String>,
    /// Start at boot. Disabled services start only via `siyanactl start`.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_restart_delay_ms() -> u64 {
    500
}
fn default_max_restarts() -> u32 {
    5
}
fn default_stop_timeout_ms() -> u64 {
    5000
}
fn default_true() -> bool {
    true
}

impl Service {
    pub fn stop_timeout(&self) -> Duration {
        Duration::from_millis(self.stop_timeout_ms)
    }

    /// Back-off before restart number `attempt` (1-based).
    pub fn restart_delay(&self, attempt: u32) -> Duration {
        let base = Duration::from_millis(self.restart_delay_ms);
        let factor = 1u32 << attempt.saturating_sub(1).min(16);
        base.saturating_mul(factor).min(MAX_RESTART_DELAY)
    }

    /// Parse one service file's contents. `fallback_name` is used when the
    /// file has no `name` field.
    pub fn parse(text: &str, fallback_name: &str) -> Result<Self, String> {
        let mut svc: Service = toml::from_str(text).map_err(|e| e.message().to_string())?;
        if svc.name.is_empty() {
            svc.name = fallback_name.to_string();
        }
        svc.validate()?;
        Ok(svc)
    }

    fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!(
                "invalid service name {:?} (use letters, digits, '-', '_', '.')",
                self.name
            ));
        }
        if self.exec.first().is_none_or(|p| p.is_empty()) {
            return Err("`exec` must name a program".into());
        }
        if let Some(dep) = self.requires.iter().find(|d| !valid_name(d)) {
            return Err(format!("invalid name in `requires`: {dep:?}"));
        }
        if self.requires.contains(&self.name) {
            return Err("a service cannot require itself".into());
        }
        Ok(())
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[derive(Debug)]
pub enum ConfigError {
    Io(String, libsiyana::Error),
    Parse(String, String),
    Duplicate(String, String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ConfigError::Io(p, e) => write!(f, "{p}: {e}"),
            ConfigError::Parse(p, e) => write!(f, "{p}: {e}"),
            ConfigError::Duplicate(name, p) => {
                write!(f, "{p}: service {name:?} is already defined")
            }
        }
    }
}

impl core::error::Error for ConfigError {}

/// Load every `*.toml` file in `dir`, sorted by file name.
pub fn load_dir(dir: &str) -> Result<Vec<Service>, ConfigError> {
    // `read_dir` returns entries sorted by name.
    let entries = fs::read_dir(dir).map_err(|e| ConfigError::Io(dir.to_string(), e))?;
    let mut services = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in entries {
        let Some(stem) = entry.name.strip_suffix(".toml") else {
            continue;
        };
        if entry.file_type != FileType::File {
            continue;
        }
        let path = format!("{}/{}", dir.trim_end_matches('/'), entry.name);
        let text = fs::read_to_string(&path).map_err(|e| ConfigError::Io(path.clone(), e))?;
        let svc = Service::parse(&text, stem).map_err(|e| ConfigError::Parse(path.clone(), e))?;
        if !seen.insert(svc.name.clone()) {
            return Err(ConfigError::Duplicate(svc.name, path));
        }
        services.push(svc);
    }
    Ok(services)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_service_gets_defaults() {
        let svc = Service::parse(r#"exec = ["/bin/true"]"#, "logd").unwrap();
        assert_eq!(svc.name, "logd");
        assert_eq!(svc.kind, Kind::Daemon);
        assert_eq!(svc.restart, Restart::OnFailure);
        assert!(svc.enabled);
        assert!(svc.requires.is_empty());
    }

    #[test]
    fn explicit_name_wins_over_file_name() {
        let svc = Service::parse("name = \"netd\"\nexec = [\"/bin/netd\"]", "file").unwrap();
        assert_eq!(svc.name, "netd");
    }

    #[test]
    fn rejects_bad_input() {
        assert!(Service::parse("exec = []", "a").is_err());
        assert!(Service::parse(r#"exec = [""]"#, "a").is_err());
        assert!(Service::parse(r#"exec = ["/x"]"#, "bad name").is_err());
        assert!(Service::parse("exec = [\"/x\"]\nrequires = [\"a\"]", "a").is_err());
        assert!(Service::parse("exec = [\"/x\"]\nbogus = 1", "a").is_err());
        assert!(Service::parse("exec = [\"/x\"]\nrestart = \"sometimes\"", "a").is_err());
    }

    #[test]
    fn restart_delay_doubles_and_caps() {
        let svc = Service::parse("exec = [\"/x\"]\nrestart_delay_ms = 100", "a").unwrap();
        assert_eq!(svc.restart_delay(1), Duration::from_millis(100));
        assert_eq!(svc.restart_delay(2), Duration::from_millis(200));
        assert_eq!(svc.restart_delay(4), Duration::from_millis(800));
        assert_eq!(svc.restart_delay(100), MAX_RESTART_DELAY);
    }
}
