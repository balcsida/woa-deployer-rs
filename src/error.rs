//! Error type shared by the whole crate.

use std::fmt;

/// 1-based position in a (preprocessed) script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl Pos {
    pub const fn new(line: u32, col: u32) -> Self {
        Self { line, col }
    }
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}", self.line, self.col)
    }
}

#[derive(Debug)]
pub enum Error {
    /// The script text is not valid.
    Syntax { pos: Pos, message: String },
    /// The script is valid but failed while running.
    Script { pos: Option<Pos>, message: String },
    /// The step is understood but this build cannot perform it yet.
    NotImplemented(String),
    /// An operating system call failed.
    Io { context: String, source: std::io::Error },
    /// Anything else, already phrased for the user.
    Message(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Message(message.into())
    }

    pub fn syntax(pos: Pos, message: impl Into<String>) -> Self {
        Error::Syntax { pos, message: message.into() }
    }

    pub fn script(pos: Pos, message: impl Into<String>) -> Self {
        Error::Script { pos: Some(pos), message: message.into() }
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io { context: context.into(), source }
    }

    /// The last Win32 error, with a description of what was being attempted.
    pub fn last_os(context: impl Into<String>) -> Self {
        Error::io(context, std::io::Error::last_os_error())
    }

    /// Position of the failing script construct, if the error has one.
    pub fn pos(&self) -> Option<Pos> {
        match self {
            Error::Syntax { pos, .. } => Some(*pos),
            Error::Script { pos, .. } => *pos,
            _ => None,
        }
    }

    /// Attach a script position to an error that does not have one yet, so
    /// that a failing function call can be traced back to its line.
    pub fn at(self, pos: Pos) -> Self {
        match self {
            Error::Script { pos: None, message } => Error::Script { pos: Some(pos), message },
            Error::Message(message) => Error::Script { pos: Some(pos), message },
            Error::Io { context, source } => Error::Script { pos: Some(pos), message: format!("{context}: {source}") },
            other => other,
        }
    }

    /// The message without any position prefix.
    pub fn message(&self) -> String {
        match self {
            Error::Syntax { message, .. } | Error::Script { message, .. } => message.clone(),
            Error::NotImplemented(what) => format!("not implemented yet: {what}"),
            Error::Io { context, source } => format!("{context}: {source}"),
            Error::Message(message) => message.clone(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pos() {
            Some(pos) => write!(f, "{pos}: {}", self.message()),
            None => f.write_str(&self.message()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
