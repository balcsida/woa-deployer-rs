use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// A server could not be reached, or the connection broke.
    Network(String),
    /// A server answered, but not with what was asked for.
    Status { url: String, status: u16 },
    /// The catalog asks callers to slow down.
    RateLimited,
    /// The catalog could not answer. The text is its reason, ready to show.
    Catalog(String),
    /// The download links are no longer valid; the catalog has to be asked again.
    Expired,
    /// A downloaded file is not the file the catalog describes.
    Corrupt { file: String },
    /// The work was asked to end before it was finished (see [`crate::Stop`]).
    Stopped,
    /// A file or folder could not be read or written.
    Io { context: String, source: std::io::Error },
    /// Anything else, already phrased for the user.
    Message(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(message: impl Into<String>) -> Error {
        Error::Message(message.into())
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Error {
        Error::Io { context: context.into(), source }
    }

    /// Whether trying the same thing again a little later may work.
    pub fn is_temporary(&self) -> bool {
        match self {
            Error::Network(_) | Error::RateLimited => true,
            Error::Status { status, .. } => matches!(status, 408 | 425 | 429 | 500..=599),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Network(message) | Error::Catalog(message) | Error::Message(message) => f.write_str(message),
            Error::Status { url, status } => write!(f, "{} answered HTTP {status}", without_query(url)),
            Error::RateLimited => f.write_str("the catalog is limiting how often it can be asked; wait a few minutes and try again"),
            Error::Expired => f.write_str("the download links have expired"),
            Error::Corrupt { file } => write!(f, "{file} was damaged on the way: it does not match its checksum"),
            Error::Stopped => f.write_str("stopped before it was finished"),
            Error::Io { context, source } => write!(f, "{context}: {source}"),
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

/// Download links carry a long signature after the `?` that says nothing to a reader.
fn without_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_readable_and_say_what_can_be_retried() {
        let status = Error::Status { url: "http://example.org/files/abc?P1=1&P4=long%2bsignature".into(), status: 503 };
        assert_eq!(status.to_string(), "http://example.org/files/abc answered HTTP 503");
        assert!(status.is_temporary() && Error::RateLimited.is_temporary() && Error::Network("x".into()).is_temporary());
        assert!(!Error::Status { url: "u".into(), status: 404 }.is_temporary());
        assert!(!Error::Expired.is_temporary() && !Error::Corrupt { file: "a.esd".into() }.is_temporary());
        assert!(!Error::Stopped.is_temporary(), "what was stopped on purpose is not tried again");
        assert_eq!(Error::Corrupt { file: "a.esd".into() }.to_string(), "a.esd was damaged on the way: it does not match its checksum");
    }
}
