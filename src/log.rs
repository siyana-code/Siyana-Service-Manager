//! Init's own log output, kernel-log style: `[   12.345] message`.
//!
//! Goes to stderr for now. Once the logging daemon (apps.md 0.2) exists,
//! this is where init will forward its messages.

use core::fmt;

use libsiyana::time::Instant;

static START: spin::Once<Instant> = spin::Once::new();

/// Fix the zero point for timestamps. Call once, early in `main`.
pub fn init() {
    START.call_once(Instant::now);
}

pub fn write(level: &str, msg: fmt::Arguments) {
    let t = START.call_once(Instant::now).elapsed();
    libsiyana::eprintln!(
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
