//! How the library reaches the network.
//!
//! It does not bring an HTTP client of its own: the program using it has one
//! already, and that one knows about the proxy and the certificates of the
//! machine it runs on. All the library needs is in [`Transport`].

use crate::error::{Error, Result};

/// The start of an answer: what the server thinks of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    /// How many bytes follow, when the server says.
    pub length: Option<u64>,
}

pub trait Transport {
    /// Fetch `url` with a GET request.
    ///
    /// When `from` is not zero, ask for the content from that byte on (an
    /// HTTP `Range` request); a server that honours it answers 206.
    ///
    /// `head` is called once, before any data, whatever the status: an
    /// answer such as 404 is not an error here, it is for `head` to judge.
    /// The body then goes to `data` in pieces. An error from either callback
    /// ends the request and is returned as it is. Failing to reach the server
    /// or losing the connection is an [`Error::Network`].
    fn get(
        &mut self,
        url: &str,
        from: u64,
        head: &mut dyn FnMut(&Head) -> Result<()>,
        data: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()>;

    /// Another connection of the same kind, to be used from another thread
    /// so that several files can be downloaded at once. A transport that
    /// does not offer this (the default) downloads one file at a time.
    fn fork(&self) -> Option<Box<dyn Transport + Send>> {
        None
    }
}

/// Fetch something small into memory, whatever the status.
pub(crate) fn fetch(transport: &mut dyn Transport, url: &str, limit: usize) -> Result<(Head, Vec<u8>)> {
    let mut answer = None;
    let mut body = Vec::new();
    transport.get(
        url,
        0,
        &mut |head| {
            answer = Some(*head);
            Ok(())
        },
        &mut |piece| {
            if body.len() + piece.len() > limit {
                return Err(Error::msg(format!(
                    "{} sent more than the {limit} bytes an answer may have",
                    url.split('?').next().unwrap_or(url)
                )));
            }
            body.extend_from_slice(piece);
            Ok(())
        },
    )?;
    let head = answer.ok_or_else(|| Error::Network(format!("{url} gave no answer")))?;
    Ok((head, body))
}

#[cfg(test)]
pub(crate) mod testing {
    //! A network made of a table of pages, with the faults a real one has.

    use std::collections::HashMap;

    use super::*;

    #[derive(Clone)]
    pub struct Page {
        pub status: u16,
        pub body: Vec<u8>,
        /// Serve the whole content with status 200 even when a range is asked for.
        pub ignores_ranges: bool,
    }

    #[derive(Default)]
    pub struct FakeTransport {
        pub pages: HashMap<String, Page>,
        /// Every request made: the address and the byte it asked to start from.
        pub requests: Vec<(String, u64)>,
        /// Break the connection after this many body bytes, once per entry.
        pub breaks: Vec<usize>,
        /// Flip a bit in the body of the next request (damage in transit), once.
        pub corrupt_next: bool,
    }

    impl FakeTransport {
        pub fn page(&mut self, url: &str, status: u16, body: &[u8]) {
            self.pages.insert(url.to_string(), Page { status, body: body.to_vec(), ignores_ranges: false });
        }
    }

    impl Transport for FakeTransport {
        fn get(
            &mut self,
            url: &str,
            from: u64,
            head: &mut dyn FnMut(&Head) -> Result<()>,
            data: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.requests.push((url.to_string(), from));
            let Some(page) = self.pages.get(url).cloned() else {
                return Err(Error::Network(format!("{url}: the host name could not be resolved")));
            };
            let from = from as usize;
            let (status, mut body) = match (page.status, from) {
                (200, 0) => (200, page.body.clone()),
                (200, _) if page.ignores_ranges => (200, page.body.clone()),
                (200, from) if from < page.body.len() => (206, page.body[from..].to_vec()),
                (200, _) => (416, Vec::new()),
                (status, _) => (status, page.body.clone()),
            };
            if std::mem::take(&mut self.corrupt_next) && !body.is_empty() {
                let middle = body.len() / 2;
                body[middle] ^= 0x01;
            }
            head(&Head { status, length: Some(body.len() as u64) })?;
            let limit = if (200..300).contains(&status) && !self.breaks.is_empty() { Some(self.breaks.remove(0)) } else { None };
            let mut sent = 0;
            for piece in body.chunks(7) {
                if limit.is_some_and(|limit| sent + piece.len() > limit) {
                    return Err(Error::Network(format!("{url}: the connection was closed unexpectedly")));
                }
                data(piece)?;
                sent += piece.len();
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeTransport;
    use super::*;

    #[test]
    fn small_answers_are_read_whole_and_large_ones_refused() {
        let mut net = FakeTransport::default();
        net.page("https://example.org/a", 200, b"hello, world");
        net.page("https://example.org/missing", 404, b"not here");
        let (head, body) = fetch(&mut net, "https://example.org/a", 100).unwrap();
        assert_eq!((head.status, body.as_slice()), (200, &b"hello, world"[..]));
        // The status is the caller's to judge, and the body may explain it.
        let (head, body) = fetch(&mut net, "https://example.org/missing", 100).unwrap();
        assert_eq!((head.status, body.as_slice()), (404, &b"not here"[..]));
        assert!(fetch(&mut net, "https://example.org/a", 5).unwrap_err().to_string().contains("more than the 5 bytes"));
        assert!(matches!(fetch(&mut net, "https://nowhere.example/", 100), Err(Error::Network(_))));
    }
}
