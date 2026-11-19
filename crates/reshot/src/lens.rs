//! Searching a capture with Google Lens in the user's own browser.
//!
//! Lens takes an image as a multipart POST to `lens.google.com/v3/upload` and answers with a
//! redirect to the results. The upload is made by the browser, not by Reshot, so the results
//! open in the user's session and Reshot never talks to Google itself. To get the bytes into
//! the browser, a one-shot server on 127.0.0.1 hands it a page that carries the image and
//! submits the form at once.
//!
//! Lens rejects the upload (403) when the request's `Origin` is the loopback page, and accepts
//! it with `Origin: null`. The page is therefore served with `Content-Security-Policy:
//! sandbox`, which gives it an opaque origin, and the browser then sends `null`.
//!
//! The server lives until the page has been fetched once, or [`DEADLINE`] passes, and serves
//! it only under a random path; nothing is written to disk.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use reshot_core::i18n::{self, tr};

/// Longest side of the image handed to Lens, in pixels. A 1440p screen goes through whole;
/// larger captures are scaled down, which Lens would do on its side anyway.
pub const MAX_SIDE: i32 = 2560;
/// How long the page is offered for: long enough for a browser that is not running yet.
const DEADLINE: Duration = Duration::from_secs(120);
const UPLOAD: &str = "https://lens.google.com/v3/upload";

/// Opens Lens on `png` in the default browser. Returns once the browser has been asked to
/// open the page; the page itself is served in the background.
pub fn search(png: &[u8]) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let path = format!("/lens/{}", token());
    let url = format!("http://127.0.0.1:{port}{path}");
    let st = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let action = format!("{UPLOAD}?hl={}&re=df&st={st}&ep=gsbubb", google_language(i18n::current().code));
    let page = page(png, &action, tr("Opening Google Lens…"));

    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("reshot-lens".into()).spawn(move || {
        let opened = reshot_platform::browser::open_url(&url);
        let ok = opened.is_ok();
        let _ = tx.send(opened);
        if ok {
            serve(listener, &path, page.as_bytes());
        }
    })?;
    rx.recv().map_err(|_| anyhow!("the browser thread ended early"))?
}

/// Accepts connections until the page has gone out once or the deadline passes.
fn serve(listener: TcpListener, path: &str, page: &[u8]) {
    if let Err(e) = listener.set_nonblocking(true) {
        log::error!("Lens: the page server could not start: {e}");
        return;
    }
    let until = Instant::now() + DEADLINE;
    while Instant::now() < until {
        match listener.accept() {
            Ok((stream, _)) => match answer(stream, path, page) {
                Ok(true) => {
                    log::info!("Lens: page delivered ({} bytes).", page.len());
                    return;
                }
                Ok(false) => {}
                Err(e) => log::warn!("Lens: a request failed: {e}"),
            },
            Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                log::warn!("Lens: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    log::warn!("Lens: the browser never asked for the page.");
}

/// Answers one request; true when it was the page.
fn answer(mut stream: TcpStream, path: &str, page: &[u8]) -> std::io::Result<bool> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 16 * 1024 {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let wanted = requested_path(&head).is_some_and(|p| p == path);
    if wanted {
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nContent-Security-Policy: sandbox allow-scripts allow-forms\r\n\
             Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
            page.len()
        );
        stream.write_all(headers.as_bytes())?;
        stream.write_all(page)?;
    } else {
        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    }
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(wanted)
}

/// The path of a `GET` request line, without its query.
fn requested_path(head: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(head).ok()?.lines().next()?;
    let mut parts = line.split(' ');
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    Some(target.split('?').next().unwrap_or(target))
}

/// 128 random bits as hex, from the OS-seeded keys std gives every `RandomState`.
fn token() -> String {
    let half = || {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.finish()
    };
    format!("{:016x}{:016x}", half(), half())
}

/// Google's `hl` value for an interface language code.
fn google_language(code: &str) -> &str {
    match code {
        "zh-Hans" => "zh-CN",
        "zh-Hant" => "zh-TW",
        "nb" => "no",
        other => other,
    }
}

/// The self-submitting page: the image goes into the form's file input through a
/// DataTransfer, the only way a script can fill one.
fn page(png: &[u8], action: &str, message: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
         <title>Google Lens</title><style>html,body{{height:100%;margin:0}}body{{display:flex;align-items:center;\
         justify-content:center;background:#202124;color:#e8eaed;font:16px system-ui,sans-serif}}</style></head>\
         <body><p>{message}</p><form id=\"f\" method=\"post\" enctype=\"multipart/form-data\" action=\"{action}\">\
         <input type=\"file\" name=\"encoded_image\" id=\"i\" hidden></form><script>\
         const b=atob(\"{image}\");const u=new Uint8Array(b.length);for(let k=0;k<b.length;k++)u[k]=b.charCodeAt(k);\
         const t=new DataTransfer();t.items.add(new File([u],\"reshot.png\",{{type:\"image/png\"}}));\
         document.getElementById(\"i\").files=t.files;document.getElementById(\"f\").submit();\
         </script></body></html>",
        message = escape(message),
        action = escape(action),
        image = base64(png),
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | ((b as u32) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xFF, 0xFE, 0x00]), "//4A");
    }

    #[test]
    fn only_a_get_of_the_exact_path_is_the_page() {
        assert_eq!(requested_path(b"GET /lens/abc HTTP/1.1\r\nHost: x\r\n\r\n"), Some("/lens/abc"));
        assert_eq!(requested_path(b"GET /lens/abc?x=1 HTTP/1.1\r\n\r\n"), Some("/lens/abc"));
        assert_eq!(requested_path(b"POST /lens/abc HTTP/1.1\r\n\r\n"), None);
        assert_eq!(requested_path(b"\xFF\xFE"), None);
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let (a, b) = (token(), token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn the_page_posts_the_image_to_lens_and_escapes_its_text() {
        let p = page(b"foo", "https://lens.google.com/v3/upload?hl=en&re=df", "<b>&</b>");
        assert!(p.contains("action=\"https://lens.google.com/v3/upload?hl=en&amp;re=df\""));
        assert!(p.contains("name=\"encoded_image\""));
        assert!(p.contains("atob(\"Zm9v\")"));
        assert!(p.contains("&lt;b&gt;&amp;&lt;/b&gt;"));
    }

    /// The page goes out once, under its path only, with the sandbox header that makes Lens
    /// accept the upload; then the server is gone.
    #[test]
    fn the_server_hands_out_the_page_once_with_the_sandbox_header() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || serve(listener, "/lens/t", b"<p>page</p>"));
        let get = |path: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
            let mut r = String::new();
            s.read_to_string(&mut r).unwrap();
            r
        };
        assert!(get("/favicon.ico").starts_with("HTTP/1.1 404"));
        let r = get("/lens/t");
        assert!(r.starts_with("HTTP/1.1 200"));
        assert!(r.contains("Content-Security-Policy: sandbox allow-scripts allow-forms\r\n"));
        assert!(r.ends_with("<p>page</p>"));
        server.join().unwrap();
        assert!(TcpStream::connect(addr).is_err(), "the listener closes after the page");
    }
}
