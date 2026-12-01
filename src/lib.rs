//! Siyana OS init and service manager.
//!
//! `siyana-init` is the first userspace process. It loads service
//! definitions, starts them in dependency order, restarts them when they
//! fail, reaps orphaned processes, and stops everything in reverse order on
//! shutdown. `siyanactl` talks to it over IPC.
//!
//! All OS access goes through `libsiyana`, and the crate uses only `core`,
//! `alloc` and `libsiyana` (never `std`), so it builds for Linux today and
//! for Siyana (`x86_64-unknown-none`) unchanged.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod config;
pub mod control;
pub mod graph;
pub mod log;
pub mod supervisor;
