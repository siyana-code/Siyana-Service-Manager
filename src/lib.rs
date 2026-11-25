//! Siyana OS init and service manager.
//!
//! `siyana-init` is the first userspace process. It loads service
//! definitions, starts them in dependency order, restarts them when they
//! fail, reaps orphaned processes, and stops everything in reverse order on
//! shutdown. `siyanactl` talks to it over a control socket.

pub mod config;
pub mod control;
pub mod graph;
pub mod log;
pub mod supervisor;
pub mod sys;
