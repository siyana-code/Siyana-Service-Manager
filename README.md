# Siyana Service Manager

`siyana-init` is the first userspace process on [Siyana OS](https://github.com/siyana-code/Siyana-OS):
it starts system services in dependency order, restarts them when they fail,
reaps orphaned processes, and shuts everything down in reverse order.
`siyanactl` controls it.

This is item **0.1** in Siyana OS's [apps roadmap](https://github.com/siyana-code/Siyana-OS/blob/develop/docs/apps.md).
Siyana does not run userspace processes yet (kernel Phase 4), so this builds
and runs on Linux today. All OS calls go through `src/sys/`, a stand-in for
`libsiyana`; moving to Siyana means adding a Siyana backend there.

## Try it

```bash
cargo run --bin siyana-init -- --config-dir examples/services
```

In another terminal:

```bash
cargo run --bin siyanactl -- status
```

```
NAME                 KIND     PID      RESTARTS  STATE
devd                 daemon   41203    0         running (6s)
flaky                daemon   -        2         restarting in 2s
logd                 daemon   41215    0         running (5s)
manual               daemon   -        0         stopped
mount                oneshot  -        0         done
shell-forker         daemon   41217    0         running (5s)
```

Other commands: `start NAME`, `stop NAME`, `restart NAME`, `shutdown`.
Ctrl-C (or SIGTERM) on `siyana-init` also shuts down cleanly.

## Service files

One TOML file per service in the config directory (default
`/etc/siyana/services`). The file name is the service name.

```toml
description = "Logging daemon"
exec = ["/bin/siyana-logd", "--foreground"]   # program + args, no shell
requires = ["devd", "mount"]                  # start after these are ready
```

| Field | Default | Meaning |
|---|---|---|
| `exec` | required | Program and arguments |
| `kind` | `"daemon"` | `daemon` is ready while running; `oneshot` is ready after it exits with 0 |
| `requires` | `[]` | Services that must be ready first |
| `restart` | `"on-failure"` | `never`, `on-failure`, `always` |
| `restart_delay_ms` | `500` | First restart delay; doubles each time, capped at 30 s |
| `max_restarts` | `5` | Consecutive failures before giving up (counter resets after 10 s of uptime) |
| `stop_timeout_ms` | `5000` | SIGTERM, then SIGKILL after this long |
| `env` | `{}` | Extra environment variables |
| `working_dir` | init's | Working directory |
| `enabled` | `true` | `false` = start only via `siyanactl start` |
| `name`, `description` | file name, `""` | |

Unknown fields, unknown dependencies and dependency cycles are errors.

## How it works

- **Ordering**: `requires` forms a graph; init sorts it (Kahn's algorithm) and
  starts a service once all its dependencies are ready.
- **Supervision**: each service runs in its own process group. When it exits,
  init restarts it per its `restart` policy with exponential back-off.
- **Reaping**: init collects every exited child, including orphans. On Linux,
  when not PID 1, it becomes a *child subreaper* so it can do this in testing.
- **Shutdown**: a service gets SIGTERM only after everything that requires it
  has stopped; SIGKILL follows after `stop_timeout_ms`.
- **PID 1 rules**: init never exits as PID 1. A bad config means it runs with
  no services; after shutdown it halts in place.

Code map: `config.rs` (service files), `graph.rs` (ordering),
`supervisor.rs` (state machine), `control.rs` (socket protocol),
`sys/` (OS interface), `src/bin/` (the two programs).

## Development

```bash
cargo test                                 # unit + end-to-end tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Branches follow Siyana OS: `develop` is the default, `main` gets releases.
