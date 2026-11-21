//! One error type: a message for the person, and an exit code for the caller.

use std::fmt;

/// Why a command failed.
#[derive(Debug)]
pub(crate) enum Error {
    /// The command line was wrong.
    Usage(String),
    /// Reading or writing a file failed.
    Io(std::io::Error),
    /// An external command (git) failed or printed something unexpected.
    External(String),
}

/// What a command prints and the exit code it ends with.
pub(crate) struct Report {
    pub(crate) text: String,
    pub(crate) code: u8,
}

impl Report {
    /// A successful report.
    pub(crate) const fn ok(text: String) -> Self {
        Self { text, code: 0 }
    }
}

/// The tool's result type.
pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn usage(message: &str) -> Self {
        Self::Usage(message.to_owned())
    }

    pub(crate) fn external(message: &str) -> Self {
        Self::External(message.to_owned())
    }

    /// Usage errors are 2, everything else 1, so a script can tell them apart.
    pub(crate) const fn code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Io(_) | Self::External(_) => 1,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::External(message) => f.write_str(message),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
