//! Structured error types and process exit-code contract for `pdf-chapters`.

use std::fmt;
use std::io;

/// Documented CLI exit codes (see `docs/cli-requirements.md` §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ExitStatus {
    /// Successful execution (`0`).
    Ok = 0,
    /// Invalid CLI flag, invalid regex, or malformed configuration (`2`).
    Usage = 2,
    /// Input PDF missing, unreadable, encrypted, or corrupt (`3`).
    InputPdf = 3,
    /// Output directory / file write or `--no-clobber` failure (`4`).
    OutputIo = 4,
    /// PDF contains no outline or zero writable sections after filtering (`5`).
    NoSections = 5,
}

impl ExitStatus {
    /// Returns the numeric process exit code.
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }
}

/// Domain error type carrying a user-actionable message and exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    /// CLI argument, regex, or configuration validation error.
    Usage(String),
    /// Input PDF reading, parsing, or encryption error.
    InputPdf(String),
    /// Output directory or PDF file I/O error.
    OutputIo(String),
    /// Missing outline or zero sections remaining after filtering.
    NoSections(String),
}

impl AppError {
    /// Maps this error to its documented [`ExitStatus`].
    #[must_use]
    pub const fn exit_status(&self) -> ExitStatus {
        match self {
            Self::Usage(_) => ExitStatus::Usage,
            Self::InputPdf(_) => ExitStatus::InputPdf,
            Self::OutputIo(_) => ExitStatus::OutputIo,
            Self::NoSections(_) => ExitStatus::NoSections,
        }
    }

    /// Wraps an input-side [`io::Error`] with path context.
    #[must_use]
    pub fn input_io(path: &str, err: &io::Error) -> Self {
        Self::InputPdf(format!("failed to read input file '{path}': {err}"))
    }

    /// Wraps an output-side [`io::Error`] with path context.
    #[must_use]
    pub fn output_io(path: &str, err: &io::Error) -> Self {
        Self::OutputIo(format!("failed to write output '{path}': {err}"))
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg)
            | Self::InputPdf(msg)
            | Self::OutputIo(msg)
            | Self::NoSections(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AppError {}
