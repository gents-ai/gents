//! Unlayered leaf: self-contained HTML callback pages and loopback HTTP server for OAuth login flows.
//!
//! Shared by `gents-chatgpt-login` and `gents-claude-login`.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;

const FONTS: [(&str, &[u8]); 2] = [
    ("Inter Variable", include_bytes!("../fonts/inter.woff2")),
    ("Lora Variable", include_bytes!("../fonts/lora.woff2")),
];

const MAX_REQUEST_HEAD_BYTES: usize = 8 * 1024;
const REQUEST_IO_TIMEOUT: Duration = Duration::from_secs(5);
const UNBLOCK_CONNECT_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackPage {
    SignedIn,
    Cancelled,
    NotCompleted,
    ExchangeFailed,
    StaleLink,
    Incomplete,
    NotFound,
}

impl CallbackPage {
    pub fn status(self) -> u16 {
        match self {
            Self::SignedIn | Self::Cancelled => 200,
            Self::NotCompleted | Self::StaleLink | Self::Incomplete => 400,
            Self::NotFound => 404,
            Self::ExchangeFailed => 502,
        }
    }

    fn reason(self) -> &'static str {
        match self.status() {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            502 => "Bad Gateway",
            _ => "OK",
        }
    }

    fn copy(self) -> Option<(&'static str, &'static str)> {
        const RETRY: &str = "Let’s try that again.";
        Some(match self {
            Self::SignedIn => (
                "You’re signed in.",
                "Return to Gents to choose your model and finish setup.<br>You can close this tab.",
            ),
            Self::Cancelled => (
                "No rush.",
                "Sign-in was cancelled.<br>Return to Gents whenever you’re ready.",
            ),
            Self::NotCompleted => (
                RETRY,
                "Sign-in wasn’t completed.<br>Return to Gents for the details.",
            ),
            Self::ExchangeFailed => (
                RETRY,
                "Sign-in couldn’t be finished.<br>Return to Gents for the details.",
            ),
            Self::StaleLink => (
                RETRY,
                "This sign-in link expired or was already used.<br>Return to Gents and sign in again.",
            ),
            Self::Incomplete => (
                RETRY,
                "The sign-in response was incomplete.<br>Return to Gents and sign in again.",
            ),
            Self::NotFound => return None,
        })
    }
}

/// Self-contained HTTP/1.1 response for a localhost OAuth callback page.
#[derive(Debug, Clone)]
pub struct CallbackResponse {
    status_code: u16,
    reason: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

impl CallbackResponse {
    pub fn status_code(&self) -> u16 {
        self.status_code
    }

    pub fn headers(&self) -> &[(&'static str, &'static str)] {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn to_http1_bytes(&self) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status_code,
            self.reason,
            self.body.len()
        );
        for (name, value) in &self.headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// A single incoming HTTP/1.1 request received by [`LoopbackServer`].
pub struct CallbackRequest {
    url: String,
    stream: TcpStream,
}

impl CallbackRequest {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn respond(mut self, response: CallbackResponse) -> io::Result<()> {
        let _ = self.stream.set_write_timeout(Some(REQUEST_IO_TIMEOUT));
        self.stream.write_all(&response.to_http1_bytes())?;
        self.stream.flush()?;
        let _ = self.stream.shutdown(Shutdown::Write);
        Ok(())
    }
}

/// Minimal loopback-only HTTP/1.1 server for OAuth redirect callbacks.
pub struct LoopbackServer {
    listener: TcpListener,
    addr: SocketAddr,
    closed: AtomicBool,
}

impl LoopbackServer {
    pub fn bind(addr: impl ToSocketAddrs) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        Ok(Self {
            listener,
            addr,
            closed: AtomicBool::new(false),
        })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn unblock(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            // Wake a thread blocked in `accept()` so it observes `closed` and exits.
            let _ = TcpStream::connect_timeout(&self.addr, UNBLOCK_CONNECT_TIMEOUT);
        }
    }

    pub fn recv(&self) -> io::Result<CallbackRequest> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "loopback callback server closed",
                ));
            }
            let (mut stream, _) = self.listener.accept()?;
            if self.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "loopback callback server closed",
                ));
            }
            if let Some(url) = read_request_target(&mut stream) {
                return Ok(CallbackRequest { url, stream });
            }
        }
    }
}

fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let _ = stream.set_read_timeout(Some(REQUEST_IO_TIMEOUT));
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST_HEAD_BYTES {
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    let line_end = buf
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(buf.len());
    let mut line_bytes = &buf[..line_end];
    if let Some(stripped) = line_bytes.strip_suffix(b"\r") {
        line_bytes = stripped;
    }
    let request_line = std::str::from_utf8(line_bytes).ok()?;
    let mut parts = request_line.split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?;
    if target.is_empty() {
        return None;
    }
    Some(target.to_string())
}

fn font_faces() -> String {
    FONTS
        .iter()
        .map(|(family, woff2)| {
            format!(
                "@font-face {{ font-family: \"{family}\"; font-style: normal; \
                 font-weight: 100 900; font-display: swap; \
                 src: url(data:font/woff2;base64,{}) format(\"woff2\"); }}",
                base64::engine::general_purpose::STANDARD.encode(woff2)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render(page: CallbackPage) -> Option<String> {
    let (title, note) = page.copy()?;
    Some(
        include_str!("callback_page.html")
            .replace("{{fonts}}", &font_faces())
            .replace("{{title}}", title)
            .replace("{{note}}", note),
    )
}

pub fn response(page: CallbackPage) -> CallbackResponse {
    let (body, content_type) = match render(page) {
        Some(html) => (html, "text/html; charset=utf-8"),
        None => ("Not found.".to_string(), "text/plain; charset=utf-8"),
    };
    CallbackResponse {
        status_code: page.status(),
        reason: page.reason(),
        headers: vec![
            ("Content-Type", content_type),
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "no-referrer"),
            ("X-Content-Type-Options", "nosniff"),
            (
                "Content-Security-Policy",
                "default-src 'none'; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            ),
        ],
        body: body.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    const PAGES: [CallbackPage; 6] = [
        CallbackPage::SignedIn,
        CallbackPage::Cancelled,
        CallbackPage::NotCompleted,
        CallbackPage::ExchangeFailed,
        CallbackPage::StaleLink,
        CallbackPage::Incomplete,
    ];

    #[test]
    fn callback_response_is_html_without_cache_or_external_resources() {
        let response = response(CallbackPage::StaleLink);
        assert_eq!(response.status_code(), 400);
        let header = |name: &str| {
            response
                .headers()
                .iter()
                .find(|(field, _)| field.eq_ignore_ascii_case(name))
                .map(|(_, value)| *value)
        };
        assert_eq!(header("Content-Type"), Some("text/html; charset=utf-8"));
        assert_eq!(header("Cache-Control"), Some("no-store"));
        assert_eq!(header("Referrer-Policy"), Some("no-referrer"));
        let csp = header("Content-Security-Policy").unwrap();
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("font-src data:"));
        for page in PAGES {
            let html = render(page).expect("a page");
            assert!(!html.contains("https://") && !html.contains("http://"));
            for (family, _) in FONTS {
                assert!(html.contains(&format!("font-family: \"{family}\"")));
            }
        }
    }

    #[test]
    fn loopback_server_handles_callback_and_unblocks_cleanly() {
        let server = Arc::new(LoopbackServer::bind("127.0.0.1:0").expect("bind"));
        let port = server.port();
        let worker_server = server.clone();
        let handle = thread::spawn(move || {
            let request = worker_server.recv().expect("callback request");
            let url = request.url().to_string();
            request
                .respond(response(CallbackPage::SignedIn))
                .expect("respond");
            url
        });

        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .write_all(b"GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("write request");
        let mut raw = String::new();
        client.read_to_string(&mut raw).expect("read response");
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "{raw}");
        assert!(raw.contains("Cache-Control: no-store\r\n"), "{raw}");
        assert!(raw.contains("You’re signed in."), "{raw}");

        let target = handle.join().expect("worker");
        assert_eq!(target, "/callback?code=abc&state=xyz");

        let wake_server = server.clone();
        let blocked = thread::spawn(move || wake_server.recv());
        // Drive one empty probe connection through recv()'s accept loop so we
        // know the worker thread is actively accepting before calling unblock().
        let mut probe = TcpStream::connect(("127.0.0.1", port)).expect("probe connect");
        let _ = probe.set_read_timeout(Some(REQUEST_IO_TIMEOUT));
        probe.shutdown(Shutdown::Write).expect("probe shutdown");
        let mut discard = Vec::new();
        let _ = probe.read_to_end(&mut discard);
        server.unblock();
        let wake_err = blocked
            .join()
            .expect("blocked worker joined")
            .err()
            .expect("unblock must interrupt blocked accept");
        assert_eq!(wake_err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn loopback_server_parses_request_line_despite_large_non_utf8_headers() {
        let server = Arc::new(LoopbackServer::bind("127.0.0.1:0").expect("bind"));
        let port = server.port();
        let worker_server = server.clone();
        let handle = thread::spawn(move || {
            let request = worker_server.recv().expect("callback request");
            let url = request.url().to_string();
            request
                .respond(response(CallbackPage::SignedIn))
                .expect("respond");
            url
        });

        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let mut payload =
            b"GET /callback?code=ok&state=123 HTTP/1.1\r\nHost: localhost\r\nCookie: ".to_vec();
        payload.extend(std::iter::repeat_n(b'a', MAX_REQUEST_HEAD_BYTES));
        payload.extend_from_slice(&[0xff, 0xfe, b'\r', b'\n', b'\r', b'\n']);
        client.write_all(&payload).expect("write request");
        let _ = client.shutdown(std::net::Shutdown::Write);

        let mut raw = String::new();
        client.read_to_string(&mut raw).expect("read response");
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "{raw}");

        let target = handle.join().expect("worker");
        assert_eq!(target, "/callback?code=ok&state=123");
    }
}
