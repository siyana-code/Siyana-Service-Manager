//! Runs the real siyana-init and siyanactl binaries against real processes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const NAME: &str = "test-init";

struct Init {
    child: Child,
    /// `SIYANA_IPC_DIR` for this test: libsiyana's Linux backend puts the
    /// control socket at `<dir>/sock/<name>`.
    ipc_dir: PathBuf,
    dir: PathBuf,
}

impl Init {
    fn start(name: &str, services: &[(&str, &str)]) -> Init {
        let base = std::env::temp_dir().join(format!("siyana-{name}-{}", std::process::id()));
        let dir = base.join("services");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in services {
            std::fs::write(dir.join(format!("{file}.toml")), text).unwrap();
        }
        let ipc_dir = base.join("ipc");
        let child = Command::new(env!("CARGO_BIN_EXE_siyana-init"))
            .env("SIYANA_IPC_DIR", &ipc_dir)
            .arg("--config-dir")
            .arg(&dir)
            .arg("--name")
            .arg(NAME)
            .spawn()
            .unwrap();
        let init = Init {
            child,
            ipc_dir,
            dir: base,
        };
        init.wait_until(|| init.socket().exists());
        init
    }

    fn socket(&self) -> PathBuf {
        self.ipc_dir.join("sock").join(NAME)
    }

    fn ctl(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_siyanactl"))
            .env("SIYANA_IPC_DIR", &self.ipc_dir)
            .arg("--name")
            .arg(NAME)
            .args(args)
            .output()
            .unwrap()
    }

    fn status(&self) -> String {
        String::from_utf8(self.ctl(&["status"]).stdout).unwrap()
    }

    fn line(&self, service: &str) -> String {
        self.status()
            .lines()
            .find(|l| l.split_whitespace().next() == Some(service))
            .unwrap_or_default()
            .to_string()
    }

    fn wait_until(&self, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(
                Instant::now() < deadline,
                "timed out; status:\n{}",
                self.status_or_empty()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn status_or_empty(&self) -> String {
        if self.socket().exists() {
            self.status()
        } else {
            String::new()
        }
    }
}

impl Drop for Init {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn pid_alive(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
}

#[test]
fn start_stop_restart_and_shutdown() {
    let mut init = Init::start(
        "e2e",
        &[
            ("base", r#"exec = ["sleep", "60"]"#),
            (
                "setup",
                "kind = \"oneshot\"\nexec = [\"sleep\", \"0.3\"]\nrequires = [\"base\"]",
            ),
            ("app", "exec = [\"sleep\", \"60\"]\nrequires = [\"setup\"]"),
            ("later", "exec = [\"sleep\", \"60\"]\nenabled = false"),
        ],
    );

    init.wait_until(|| init.line("app").contains("running"));
    assert!(init.line("setup").contains("done"));
    assert!(init.line("later").contains("stopped"));

    // start / stop
    assert!(init.ctl(&["start", "later"]).status.success());
    init.wait_until(|| init.line("later").contains("running"));
    let later_pid = init
        .line("later")
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();
    assert!(init.ctl(&["stop", "later"]).status.success());
    init.wait_until(|| init.line("later").contains("stopped"));
    init.wait_until(|| !pid_alive(&later_pid));

    // restart gives a new pid
    let old = init
        .line("app")
        .split_whitespace()
        .nth(2)
        .unwrap()
        .to_string();
    assert!(init.ctl(&["restart", "app"]).status.success());
    init.wait_until(|| {
        let l = init.line("app");
        l.contains("running") && l.split_whitespace().nth(2) != Some(&old)
    });

    // errors come back as a non-zero exit
    let bad = init.ctl(&["stop", "nope"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("no such service"));

    assert!(init.ctl(&["shutdown"]).status.success());
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = init.child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "init did not exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    assert!(
        !init.socket().exists(),
        "endpoint should be removed on exit"
    );
}

#[test]
fn bad_config_exits_with_error() {
    let base = std::env::temp_dir().join(format!("siyana-bad-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("a.toml"), "exec = [\"x\"]\nrequires = [\"b\"]").unwrap();
    std::fs::write(base.join("b.toml"), "exec = [\"x\"]\nrequires = [\"a\"]").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_siyana-init"))
        .arg("--config-dir")
        .arg(&base)
        .env("SIYANA_IPC_DIR", base.join("ipc"))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&base);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("dependency cycle"));
}

/// Processes whose command line starts with `prefix`.
fn processes_with(prefix: &str) -> Vec<String> {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|e| std::fs::read(e.ok()?.path().join("cmdline")).ok())
        .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " "))
        .filter(|cmd| cmd.starts_with(prefix))
        .collect()
}

#[test]
fn terminate_request_stops_service_and_its_children() {
    // A unique sleep length marks this test's processes.
    let marker = format!("61.{}", std::process::id());
    let mut init = Init::start(
        "term",
        &[(
            "forker",
            &format!("exec = [\"/bin/sh\", \"-c\", \"sleep {marker} & sleep {marker}; wait\"]"),
        )],
    );
    init.wait_until(|| processes_with(&format!("sleep {marker}")).len() == 2);

    // What Ctrl-C or a Terminate from another process looks like on Linux.
    let pid = init.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = init.child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "init did not exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    init.wait_until(|| processes_with(&format!("sleep {marker}")).is_empty());
}
