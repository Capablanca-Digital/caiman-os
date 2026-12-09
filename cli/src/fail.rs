//! How a command ends when it does not end well.
//!
//! The exit code tells a calling program what kind of trouble it was
//! without reading the message.

/// 1: something else. 2: the command line (clap uses it too).
pub const OTHER: i32 = 1;
pub const USAGE: i32 = 2;
/// The API did not answer at all.
pub const UNREACHABLE: i32 = 3;
/// The API answered that this caller may not do it (401, 403).
pub const REFUSED: i32 = 4;
/// There is no such machine, network or node (404).
pub const NOT_FOUND: i32 = 5;
/// It cannot be done now: it conflicts with how things stand, or the
/// cluster has no majority (409, 503).
pub const NOT_NOW: i32 = 6;

#[derive(Debug)]
pub struct Fail {
    pub code: i32,
    pub message: String,
}

impl Fail {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    pub fn other(message: impl Into<String>) -> Self {
        Self::new(OTHER, message)
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(USAGE, message)
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::other(e.to_string())
    }
}

pub type Done<T = ()> = Result<T, Fail>;
