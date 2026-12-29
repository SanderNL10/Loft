//! HTTPS downloads through WinHTTP, for the updater.
//!
//! Redirects are followed by hand, so every hop is checked against the caller's list of allowed hosts.

use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::ptr;
use windows::Win32::Networking::WinHttp::*;
use windows::core::PCWSTR;

use super::wide;

/// Resolve, connect, send and receive timeouts in milliseconds.
type Timeouts = (i32, i32, i32, i32);
/// For small text files.
pub const QUICK: Timeouts = (5_000, 6_000, 10_000, 15_000);
/// For programs.
pub const DOWNLOAD: Timeouts = (10_000, 15_000, 30_000, 120_000);

pub const NOT_FOUND: &str = "Server returned HTTP 404";

pub struct Request<'a> {
    pub user_agent: &'a str,
    pub accept: Option<&'a str>,
    pub timeouts: Timeouts,
    pub max_redirects: usize,
    /// Called with the host and path of every hop; an error stops the request.
    pub check: fn(&str, &str) -> Result<(), String>,
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// An open response. The handles close in this order: request, connection, session.
pub struct Response {
    request: Handle,
    _connection: Handle,
    _session: Handle,
    /// Size announced by the server, or 0.
    pub content_len: u64,
}

fn open_handle(raw: *mut c_void, error: &str) -> Result<Handle, String> {
    if raw.is_null() {
        Err(error.to_string())
    } else {
        Ok(Handle(raw))
    }
}

pub fn get(url: &str, options: &Request) -> Result<Response, String> {
    let agent = wide(options.user_agent);
    let session = open_handle(
        unsafe {
            WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "Could not initialize WinHTTP",
    )?;
    let (resolve, connect, send, receive) = options.timeouts;
    unsafe { WinHttpSetTimeouts(session.0, resolve, connect, send, receive) }
        .map_err(|_| "Could not initialize WinHTTP".to_string())?;

    let verb = wide("GET");
    // Without the closing zero: the binding sends the slice length.
    let headers = options.accept.map(|a| format!("Accept: {a}\r\n").encode_utf16().collect::<Vec<_>>());

    let mut current_url = url.to_string();
    for _hop in 0..=options.max_redirects {
        let (host, port, path) = parse_https_url(&current_url)?;
        (options.check)(&host, &path)?;

        let host_w = wide(&host);
        let connection = open_handle(
            unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) },
            "Offline or unreachable: could not connect",
        )?;
        let path_w = wide(&path);
        let request = open_handle(
            unsafe {
                WinHttpOpenRequest(
                    connection.0,
                    PCWSTR(verb.as_ptr()),
                    PCWSTR(path_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            },
            "Could not open HTTPS request",
        )?;

        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        unsafe {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&redirect_policy.to_ne_bytes()),
            )
        }
        .map_err(|_| "Could not configure redirect policy".to_string())?;
        unsafe { WinHttpSendRequest(request.0, headers.as_deref(), None, 0, 0, 0) }
            .map_err(|_| "Offline or unreachable: network request failed".to_string())?;
        unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) }
            .map_err(|_| "Offline or unreachable: no response from server".to_string())?;

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut status_len,
                ptr::null_mut(),
            )
        }
        .map_err(|_| "Could not read HTTP status".to_string())?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = query_header_string(request.0, WINHTTP_QUERY_LOCATION)
                .ok_or_else(|| "Redirect missing Location header".to_string())?;
            current_url = resolve_redirect_url(&current_url, &location)?;
            continue;
        }
        if status != 200 {
            return Err(format!("Server returned HTTP {status}"));
        }
        if query_header_string(request.0, WINHTTP_QUERY_CONTENT_TYPE).is_some_and(|ct| is_html_content_type(&ct)) {
            return Err("Unexpected web page instead of a file".to_string());
        }
        let content_len = query_header_string(request.0, WINHTTP_QUERY_CONTENT_LENGTH)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        return Ok(Response { request, _connection: connection, _session: session, content_len });
    }
    Err("Too many redirects".to_string())
}

impl Response {
    /// Passes the body to `sink` in pieces and fails once it is larger than `max_bytes`.
    fn read_body(&self, max_bytes: u64, mut sink: impl FnMut(&[u8]) -> Result<(), String>) -> Result<u64, String> {
        const TOO_BIG: &str = "Download exceeded maximum safe size";
        if self.content_len > max_bytes {
            return Err(TOO_BIG.to_string());
        }
        let mut total = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut available: u32 = 0;
            unsafe { WinHttpQueryDataAvailable(self.request.0, &mut available) }
                .map_err(|_| "Offline or unreachable: failed while reading response".to_string())?;
            if available == 0 {
                return Ok(total);
            }
            let want = (available as usize).min(buf.len()) as u32;
            let mut read: u32 = 0;
            unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr() as *mut c_void, want, &mut read) }
                .map_err(|_| "Offline or unreachable: failed while downloading".to_string())?;
            if read == 0 {
                return Ok(total);
            }
            total += u64::from(read);
            if total > max_bytes {
                return Err(TOO_BIG.to_string());
            }
            sink(&buf[..read as usize])?;
        }
    }

    pub fn into_bytes(self, max_bytes: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.read_body(max_bytes as u64, |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(out)
    }

    /// Writes the body to `path` and returns its size. `on_progress` gets the bytes so far.
    /// A failed download leaves no file behind.
    pub fn save_to(self, path: &Path, max_bytes: u64, mut on_progress: impl FnMut(u64)) -> Result<u64, String> {
        let mut file = fs::File::create(path).map_err(|e| format!("Could not create temp file: {e}"))?;
        let mut done = 0u64;
        let result = self
            .read_body(max_bytes, |chunk| {
                file.write_all(chunk).map_err(|e| format!("Write error: {e}"))?;
                done += chunk.len() as u64;
                on_progress(done);
                Ok(())
            })
            .and_then(|size| file.sync_all().map(|_| size).map_err(|e| format!("Sync error: {e}")));
        drop(file);
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
}

pub(crate) fn is_html_content_type(content_type: &str) -> bool {
    content_type.to_ascii_lowercase().contains("text/html")
}

pub(crate) fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Only HTTPS URLs are allowed".to_string())?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err("Empty host in URL".to_string());
    }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "Invalid port".to_string())?),
        None => (host_port, 443u16),
    };
    Ok((host.to_string(), port, path.to_string()))
}

pub(crate) fn resolve_redirect_url(current_url: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err("Empty redirect Location header".to_string());
    }
    if loc.starts_with("https://") {
        return Ok(loc.to_string());
    }
    if loc.starts_with("http://") {
        return Err("Blocked insecure HTTP redirect".to_string());
    }
    if loc.starts_with("//") {
        return Ok(format!("https:{loc}"));
    }
    if loc.starts_with('/') {
        let rest = current_url
            .strip_prefix("https://")
            .ok_or_else(|| "Only HTTPS URLs are allowed".to_string())?;
        let authority = rest.split('/').next().unwrap_or(rest);
        return Ok(format!("https://{authority}{loc}"));
    }
    Err("Unsupported relative redirect URL".to_string())
}

pub(crate) fn query_header_string(req: *mut c_void, query: u32) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let query_into = |buf: &mut [u16], len: &mut u32| unsafe {
        WinHttpQueryHeaders(req, query, PCWSTR::null(), Some(buf.as_mut_ptr().cast()), len, ptr::null_mut()).is_ok()
    };
    if !query_into(&mut buf, &mut byte_len) {
        let needed_u16 = (byte_len as usize).div_ceil(2);
        if needed_u16 == 0 || needed_u16 > 8192 {
            return None;
        }
        buf.resize(needed_u16, 0);
        byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        if !query_into(&mut buf, &mut byte_len) {
            return None;
        }
    }
    let char_len = (byte_len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..char_len]);
    let trimmed = s.trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_web_pages() {
        assert!(is_html_content_type("text/html; charset=UTF-8"));
        assert!(is_html_content_type("TEXT/HTML"));
        assert!(!is_html_content_type("application/octet-stream"));
        assert!(!is_html_content_type("application/json"));
    }
}
