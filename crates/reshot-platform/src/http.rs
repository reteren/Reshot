//! HTTPS GET through WinHTTP: Windows' own TLS, certificate store and proxy settings, so an
//! update check works wherever the browser does, without bundling a TLS stack.

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, w};

/// One WinHTTP handle, closed on drop.
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from WinHTTP and is closed exactly once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn handle(raw: *mut core::ffi::c_void, what: &str) -> Result<Handle> {
    if raw.is_null() {
        bail!("{what} failed: {}", windows::core::Error::from_win32());
    }
    Ok(Handle(raw))
}

/// An open, answered request. The session and connection outlive it in the same struct.
struct Request {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

/// `https://host/path` split for WinHTTP. Anything else is refused.
fn split(url: &str) -> Result<(&str, &str)> {
    let rest = url.strip_prefix("https://").ok_or_else(|| anyhow!("only https addresses are fetched: {url}"))?;
    let (host, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    if host.is_empty() || host.contains(['@', ':']) {
        bail!("unsupported address: {url}");
    }
    Ok((host, path))
}

fn open(url: &str, user_agent: &str, accept: &str) -> Result<Request> {
    let (host, path) = split(url)?;
    // SAFETY: every pointer handed over is a live HSTRING or a static wide string for the
    // duration of its call; handles are owned by `Handle` and closed once.
    unsafe {
        let session = handle(
            WinHttpOpen(&HSTRING::from(user_agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            "WinHttpOpen",
        )?;
        // Resolve, connect, send, receive: generous for a slow link, finite for a dead one.
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000).context("WinHttpSetTimeouts")?;
        let connection = handle(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0), "WinHttpConnect")?;
        let request = handle(
            WinHttpOpenRequest(connection.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        WinHttpAddRequestHeaders(request.0, &headers, WINHTTP_ADDREQ_FLAG_ADD).context("WinHttpAddRequestHeaders")?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).with_context(|| format!("could not reach {host}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).with_context(|| format!("no answer from {host}"))?;
        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut size,
            std::ptr::null_mut(),
        )
        .context("WinHttpQueryHeaders")?;
        if status != 200 {
            bail!("{host} answered HTTP {status}");
        }
        Ok(Request { request, _connection: connection, _session: session })
    }
}

/// Streams the body into `sink`, at most `limit` bytes, reporting the running total.
fn read(req: &Request, sink: &mut dyn Write, limit: u64, progress: &mut dyn FnMut(u64)) -> Result<u64> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let mut got = 0u32;
        // SAFETY: buf is a live buffer of the size given.
        unsafe { WinHttpReadData(req.request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut got) }
            .context("the download was interrupted")?;
        if got == 0 {
            return Ok(total);
        }
        total += got as u64;
        if total > limit {
            bail!("the response is larger than expected");
        }
        sink.write_all(&buf[..got as usize])?;
        progress(total);
    }
}

/// A whole small response, such as an API answer.
pub fn get(url: &str, user_agent: &str, accept: &str, limit: u64) -> Result<Vec<u8>> {
    let req = open(url, user_agent, accept)?;
    let mut body = Vec::new();
    read(&req, &mut body, limit, &mut |_| {})?;
    Ok(body)
}

/// A large response written into `sink` as it arrives. Redirects (GitHub serves release
/// assets from another host) are followed by WinHTTP, never from https to http.
pub fn download(url: &str, user_agent: &str, sink: &mut dyn Write, limit: u64, progress: &mut dyn FnMut(u64)) -> Result<u64> {
    let req = open(url, user_agent, "application/octet-stream")?;
    read(&req, sink, limit, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_https_addresses_are_accepted() {
        assert_eq!(split("https://api.github.com/repos/x").unwrap(), ("api.github.com", "/repos/x"));
        assert_eq!(split("https://github.com").unwrap(), ("github.com", "/"));
        assert!(split("http://github.com/").is_err());
        assert!(split("https://user@github.com/").is_err());
        assert!(split("https://github.com:8443/").is_err());
        assert!(split("file:///C:/x").is_err());
    }

    /// Talks to GitHub: `cargo test -p reshot-platform live_release -- --ignored`. Fetches
    /// the latest release, then downloads its installer through the redirect and checks the
    /// digest GitHub reports.
    #[test]
    #[ignore]
    fn live_release_download_matches_its_digest() {
        use sha2::{Digest, Sha256};
        let ua = "Reshot-test";
        let json = get(reshot_core::update::LATEST_URL, ua, "application/vnd.github+json", 4 << 20).unwrap();
        let release = reshot_core::update::parse_release(std::str::from_utf8(&json).unwrap()).unwrap();
        let installer = release.installer.expect("the latest release has a verified installer");
        let mut hasher = Sha256::new();
        struct HashSink<'a>(&'a mut Sha256);
        impl Write for HashSink<'_> {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.update(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut last = 0;
        let n = download(&installer.url, ua, &mut HashSink(&mut hasher), installer.size + 1, &mut |t| last = t).unwrap();
        assert_eq!(n, installer.size);
        assert_eq!(last, n);
        assert_eq!(hasher.finalize().as_slice(), installer.sha256);
    }
}
