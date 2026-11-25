//! Init's own log output, kernel-log style: `[   12.345] message`.
//!
//! Goes to stderr for now. Once the logging daemon (apps.md 0.2) exists,
//! this is where init will forward its messages.

use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

/// Fix the zero point for timestamps. Call once, early in `main`.
pub fn init() {
    START.get_or_init(Instant::now);
}

pub fn write(level: &str, msg: std::fmt::Arguments) {
    let t = START.get_or_init(Instant::now).elapsed();
    eprintln!(
        "[{:5}.{:03}] siyana-init: {level}{msg}",
        t.as_secs(),
        t.subsec_millis()
    );
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log::write("", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::log::write("warning: ", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::log::write("error: ", format_args!($($arg)*)) };
}
