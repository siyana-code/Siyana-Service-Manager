# Siyana Service Manager

`siyana-init` is the first userspace process on [Siyana OS](https://github.com/siyana-code/Siyana-OS):
it starts system services in dependency order, restarts them when they fail,
reaps orphaned processes, and shuts everything down in reverse order.
`siyanactl` controls it.

This is item **0.1** in Siyana OS's [apps roadmap](https://github.com/siyana-code/Siyana-OS/blob/develop/docs/apps.md).

It is written against [`libsiyana`](https://github.com/siyana-code/Siyana-OS/tree/develop/libsiyana)
and uses only `core`, `alloc` and `libsiyana`, never `std`. The same code:

- **runs on Linux today**, through libsiyana's Linux backend, and
- **builds for Siyana** (`x86_64-unknown-none`) as static ELF binaries that
  run once the kernel implements processes (Phase 4).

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

`siyanactl` finds init by its IPC name, `siyana-init` by default (`--name`
on both programs changes it). On Linux, libsiyana keeps IPC endpoints under
`$SIYANA_IPC_DIR`, default `$XDG_RUNTIME_DIR/siyana-ipc`.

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
| `stop_timeout_ms` | `5000` | Ask to stop (Terminate), then force (Kill) after this long |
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
- **Events, not signals**: the main loop waits on libsiyana's event queue,
  which delivers `Shutdown` (Ctrl-C / Terminate), `ChildExited`, and
  `Readable` when `siyanactl` connects. No signal handlers anywhere.
- **Reaping**: init collects every exited child, including orphans. When not
  PID 1 it calls `become_reaper()` so this also works while testing on Linux.
- **Shutdown**: a service is asked to stop (Terminate) only after everything
  that requires it has stopped; Kill follows after `stop_timeout_ms`.
- **PID 1 rules**: init never exits as PID 1. A bad config means it runs with
  no services; after shutdown it halts in place.

Code map: `config.rs` (service files), `graph.rs` (ordering),
`supervisor.rs` (state machine, OS access via a `Platform` trait so tests use
a fake), `control.rs` (IPC protocol), `log.rs`, `src/bin/` (the two programs).

## Development

```bash
cargo test                                 # unit + end-to-end tests (Linux)
cargo clippy --all-targets -- -D warnings
cargo fmt --check

rustup target add x86_64-unknown-none      # once
cargo build --release --target x86_64-unknown-none   # Siyana binaries
```

The Siyana build is the check that nothing uses `std`: if it compiles for
`x86_64-unknown-none`, it will run on Siyana. CI runs it on every push.

Branches follow Siyana OS: `develop` is the default, `main` gets releases.
