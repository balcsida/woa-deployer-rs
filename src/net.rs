//! HTTP downloads through WinHTTP, the HTTP stack that ships with Windows.
//!
//! WinHTTP brings TLS, the system proxy configuration and redirect handling,
//! so nothing has to be bundled for any of them.

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_DECOMPRESSION_FLAG_DEFLATE, WINHTTP_DECOMPRESSION_FLAG_GZIP,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};

use crate::error::{Error, Result};

/// Sent with every request. Deliberately generic: it identifies the tool, not the user.
const USER_AGENT: &str = concat!("woa-deployer/", env!("CARGO_PKG_VERSION"));

/// Called with the bytes received so far and the total, when the server says.
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

pub trait Net {
    /// Fetch a small resource, such as an API response, into memory.
    fn get(&mut self, url: &str) -> Result<Vec<u8>>;
    /// Fetch a resource into a file.
    fn download(&mut self, url: &str, destination: &Path, progress: Progress) -> Result<()>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct Url {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Url> {
        let bad = |why: &str| Error::msg(format!("'{url}' is not a usable URL: {why}"));
        let (scheme, rest) = url.trim().split_once("://").ok_or_else(|| bad("the scheme is missing"))?;
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return Err(bad("only http and https are supported")),
        };
        let rest = rest.split('#').next().unwrap_or_default();
        let split = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(split);
        if authority.contains('@') {
            return Err(bad("credentials in URLs are not supported"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| bad("the port is not a number"))?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err(bad("the host is missing"));
        }
        let path = match path {
            "" => "/".to_string(),
            query if query.starts_with('?') => format!("/{query}"),
            path => path.replace(' ', "%20"),
        };
        Ok(Url { secure, host: host.to_string(), port, path })
    }
}

/// Percent-encode one path segment or query value.
pub fn encode_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Undo percent-encoding; malformed escapes are kept as they are.
pub fn decode_component(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten().and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                decoded.push(byte);
                i += 3;
            }
            None => {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

struct Internet(*mut c_void);

// SAFETY: WinHTTP handles are not tied to the thread that opened them.
unsafe impl Send for Internet {}

impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: the handle came from a WinHttp* open call and is closed exactly once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn failure(action: &str, url: &Url) -> Error {
    // SAFETY: GetLastError has no preconditions.
    let code = unsafe { GetLastError() };
    let reason = match code {
        12002 => "the request timed out".to_string(),
        12007 => "the host name could not be resolved".to_string(),
        12029 => "the connection could not be established".to_string(),
        12030 => "the connection was closed unexpectedly".to_string(),
        12152 => "the server sent an invalid response".to_string(),
        12175 => "the secure connection could not be verified".to_string(),
        _ => format!("WinHTTP error {code}"),
    };
    Error::msg(format!("{action} {}{}: {reason}", url.host, url.path))
}

pub struct WinHttp {
    session: Internet,
}

impl WinHttp {
    pub fn new() -> Result<WinHttp> {
        let agent = wide(USER_AGENT);
        // SAFETY: `agent` is NUL-terminated and outlives the call; the proxy strings are optional.
        let session = unsafe { WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0) };
        if session.is_null() {
            return Err(Error::last_os("cannot start WinHTTP"));
        }
        // SAFETY: `session` is a live session handle.
        unsafe { WinHttpSetTimeouts(session, 30_000, 30_000, 30_000, 120_000) };
        Ok(WinHttp { session: Internet(session) })
    }

    /// A GET request whose answer must be a success.
    fn fetch(&self, address: &str, on_length: &mut dyn FnMut(Option<u64>), sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let url = Url::parse(address)?;
        self.request(
            address,
            0,
            &mut |status, length| {
                if !(200..300).contains(&status) {
                    let hint = match (status, url.host.as_str()) {
                        (403 | 429, "api.github.com") => {
                            " (GitHub limits anonymous API use; wait, or set the GITHUB_TOKEN environment variable)"
                        }
                        _ => "",
                    };
                    return Err(Error::msg(format!("{}{} answered HTTP {status}{hint}", url.host, url.path)));
                }
                on_length(length);
                Ok(())
            },
            sink,
        )
    }

    /// A GET request, from byte `from` of the content on when that is not
    /// zero. `on_head` is given the status and the announced length before
    /// any data, whatever the status; an error from it ends the request.
    fn request(
        &self,
        address: &str,
        from: u64,
        on_head: &mut dyn FnMut(u32, Option<u64>) -> Result<()>,
        sink: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let url = Url::parse(address)?;
        let host = wide(&url.host);
        // SAFETY: the session handle is live and `host` is NUL-terminated.
        let connection = unsafe { WinHttpConnect(self.session.0, host.as_ptr(), url.port, 0) };
        if connection.is_null() {
            return Err(failure("cannot connect to", &url));
        }
        let connection = Internet(connection);

        let (verb, path) = (wide("GET"), wide(&url.path));
        let flags = if url.secure { WINHTTP_FLAG_SECURE } else { 0 };
        // SAFETY: the connection handle is live; the strings are NUL-terminated; the rest are optional.
        let request = unsafe { WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), flags) };
        if request.is_null() {
            return Err(failure("cannot prepare a request to", &url));
        }
        let request = Internet(request);

        let decompression: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
        // SAFETY: the option value is a live u32 of the stated size. Failure only means no compression.
        unsafe { WinHttpSetOption(request.0, WINHTTP_OPTION_DECOMPRESSION, (&raw const decompression).cast(), 4) };

        let mut headers = request_headers(&url);
        if from > 0 {
            headers.push_str(&format!("Range: bytes={from}-\r\n"));
        }
        let headers = wide(&headers);
        // SAFETY: the request handle is live; u32::MAX tells WinHTTP the headers are NUL-terminated.
        unsafe { WinHttpAddRequestHeaders(request.0, headers.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD) };

        // SAFETY: the request handle is live; no extra headers or body are sent.
        if unsafe { WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) } == 0 {
            return Err(failure("cannot reach", &url));
        }
        // SAFETY: the request handle is live.
        if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
            return Err(failure("no response from", &url));
        }

        let mut status = 0u32;
        let mut size = 4u32;
        // SAFETY: `status` and `size` are live outputs of the stated sizes.
        let got_status = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &mut size,
                null_mut(),
            )
        } != 0;
        if !got_status {
            return Err(failure("no status from", &url));
        }

        let mut length = 0u64;
        let mut size = 8u32;
        // SAFETY: `length` and `size` are live outputs of the stated sizes.
        let has_length = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                null(),
                (&raw mut length).cast(),
                &mut size,
                null_mut(),
            )
        } != 0;
        on_head(status, has_length.then_some(length))?;

        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let mut read = 0u32;
            // SAFETY: `buffer` is writable for the length passed and `read` is a live output.
            if unsafe { WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read) } == 0 {
                return Err(failure("the download was interrupted from", &url));
            }
            if read == 0 {
                return Ok(());
            }
            sink(&buffer[..read as usize])?;
        }
    }
}

fn request_headers(url: &Url) -> String {
    let mut headers = String::new();
    if url.host.eq_ignore_ascii_case("api.github.com") {
        headers.push_str("Accept: application/vnd.github+json\r\n");
        // Optional: lifts GitHub's anonymous rate limit. Only ever sent to api.github.com.
        if let Ok(token) = std::env::var("GITHUB_TOKEN")
            && !token.trim().is_empty()
            && url.secure
        {
            headers.push_str(&format!("Authorization: Bearer {}\r\n", token.trim()));
        }
    } else {
        headers.push_str("Accept: */*\r\n");
    }
    headers
}

impl Net for WinHttp {
    fn get(&mut self, url: &str) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        self.fetch(url, &mut |_| {}, &mut |chunk| {
            body.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(body)
    }

    fn download(&mut self, url: &str, destination: &Path, progress: Progress) -> Result<()> {
        let mut file = File::create(destination).map_err(|e| Error::io(format!("cannot create {}", destination.display()), e))?;
        let total = std::cell::Cell::new(None);
        let mut received = 0u64;
        let result = self.fetch(url, &mut |length| total.set(length), &mut |chunk| {
            file.write_all(chunk).map_err(|e| Error::io(format!("cannot write {}", destination.display()), e))?;
            received += chunk.len() as u64;
            // A compressed transfer delivers more bytes than the announced length.
            progress(received, total.get().filter(|total| *total >= received));
            Ok(())
        });
        if result.is_err() {
            drop(file);
            let _ = std::fs::remove_file(destination);
        }
        result
    }
}

/// The image fetching library reaches the network through this client, so
/// that it uses the same proxy settings and certificates as everything else.
impl uup::Transport for WinHttp {
    fn get(
        &mut self,
        url: &str,
        from: u64,
        head: &mut dyn FnMut(&uup::Head) -> uup::Result<()>,
        data: &mut dyn FnMut(&[u8]) -> uup::Result<()>,
    ) -> uup::Result<()> {
        // An error from the library's callbacks has to come back out as it
        // is, through a request that only knows this crate's errors.
        let refused = std::cell::RefCell::new(None);
        let stop = |error: uup::Error| {
            *refused.borrow_mut() = Some(error);
            Error::msg("stopped by the caller")
        };
        let result =
            self.request(url, from, &mut |status, length| head(&uup::Head { status: status as u16, length }).map_err(stop), &mut |piece| {
                data(piece).map_err(stop)
            });
        match (refused.into_inner(), result) {
            (Some(error), _) => Err(error),
            (None, Err(error)) => Err(uup::Error::Network(error.to_string())),
            (None, Ok(())) => Ok(()),
        }
    }

    /// Another session, so that several files can be downloaded at once.
    fn fork(&self) -> Option<Box<dyn uup::Transport + Send>> {
        WinHttp::new().ok().map(|http| Box::new(http) as Box<dyn uup::Transport + Send>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_split_into_their_parts() {
        assert_eq!(
            Url::parse("https://api.github.com/repos/a/b/releases?per_page=100").unwrap(),
            Url { secure: true, host: "api.github.com".into(), port: 443, path: "/repos/a/b/releases?per_page=100".into() }
        );
        assert_eq!(
            Url::parse("http://example.org:8080").unwrap(),
            Url { secure: false, host: "example.org".into(), port: 8080, path: "/".into() }
        );
        assert_eq!(Url::parse("HTTPS://example.org?x=1#frag").unwrap().path, "/?x=1");
        assert_eq!(Url::parse("https://dev.azure.com/Org/Boot Shim/_apis").unwrap().path, "/Org/Boot%20Shim/_apis");
    }

    #[test]
    fn unusable_urls_are_rejected() {
        for bad in ["example.org/a", "ftp://example.org/a", "https:///a", "https://user:pw@example.org/", "https://example.org:port/"] {
            assert!(Url::parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn component_encoding_round_trips() {
        assert_eq!(encode_component("Boot Shim"), "Boot%20Shim");
        assert_eq!(encode_component("UEFI Loader for 8992 and 8994"), "UEFI%20Loader%20for%208992%20and%208994");
        assert_eq!(decode_component("UEFI%20Loader%20for%208992"), "UEFI Loader for 8992");
        assert_eq!(decode_component("100%"), "100%");
        assert_eq!(decode_component(&encode_component("a/b?c=d&e é")), "a/b?c=d&e é");
    }
}
