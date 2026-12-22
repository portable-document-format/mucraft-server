//! HTTP/1.1 (RFC 9112): requests read, answers written.

use std::io::{BufRead, Read, Write};

/// The most bytes of a request before its body.
const HEAD: usize = 64 << 10;

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    /// Without the query.
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The connection stays open after the answer.
    pub keep: bool,
}

/// What is wrong with a request, as the status that says so.
#[derive(Debug, PartialEq)]
pub enum Bad {
    /// The other side is gone, or has nothing to say.
    Closed,
    Status(u16, &'static str),
}

impl From<std::io::Error> for Bad {
    fn from(_: std::io::Error) -> Bad {
        Bad::Closed
    }
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
}

fn line(r: &mut impl BufRead, left: &mut usize) -> Result<String, Bad> {
    let mut v = Vec::new();
    let n = r.by_ref().take(*left as u64).read_until(b'\n', &mut v)?;
    if n == 0 {
        return Err(Bad::Closed);
    }
    *left -= n;
    if v.pop() != Some(b'\n') {
        return Err(Bad::Status(431, "The headers are too large"));
    }
    if v.last() == Some(&b'\r') {
        v.pop();
    }
    Ok(String::from_utf8_lossy(&v).into_owned())
}

/// Reads a request, whose body has at most `most` bytes. `go` decides, when
/// all but the body is there, whether that is read; it is told whether the
/// other side waits for a word before it sends the body.
pub fn read(r: &mut impl BufRead, most: usize, go: &mut dyn FnMut(&Request, bool) -> std::io::Result<bool>) -> Result<Request, Bad> {
    let mut left = HEAD;
    let mut first = line(r, &mut left)?;
    // Empty lines before a request do not count.
    while first.is_empty() {
        first = line(r, &mut left)?;
    }
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(Bad::Status(400, "This is no HTTP request")) };
    if !version.starts_with("HTTP/1.") || method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(Bad::Status(400, "This is no HTTP request"));
    }
    let target = target.split_once("://").map_or(target, |(_, r)| r.find('/').map_or("/", |i| &r[i..]));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut q = Request { method: method.to_ascii_uppercase(), path: unescape(path), query: query.into(), ..Request::default() };
    loop {
        let l = line(r, &mut left)?;
        if l.is_empty() {
            break;
        }
        let Some((k, v)) = l.split_once(':').filter(|(k, _)| !k.is_empty() && !k.ends_with([' ', '\t'])) else { return Err(Bad::Status(400, "A header is malformed")) };
        q.headers.push((k.to_string(), v.trim().to_string()));
    }
    let has = |name: &str, word: &str| q.headers.iter().filter(|h| h.0.eq_ignore_ascii_case(name)).any(|h| h.1.split(',').any(|v| v.trim().eq_ignore_ascii_case(word)));
    q.keep = if version == "HTTP/1.0" { has("Connection", "keep-alive") } else { !has("Connection", "close") };
    let chunked = has("Transfer-Encoding", "chunked");
    let mut length = None;
    for (_, v) in q.headers.iter().filter(|h| h.0.eq_ignore_ascii_case("Content-Length")) {
        let n = v.parse::<usize>().ok().filter(|_| v.bytes().all(|b| b.is_ascii_digit()));
        if n.is_none() || length.is_some() && length != n || chunked {
            return Err(Bad::Status(400, "The length of the body is not clear"));
        }
        length = n;
    }
    if q.header("Transfer-Encoding").is_some() && !chunked {
        return Err(Bad::Status(501, "This transfer encoding is not known"));
    }
    if length.is_some_and(|n| n > most) {
        return Err(Bad::Status(413, "The request is too large"));
    }
    let more = chunked || length.is_some_and(|n| n > 0);
    if !go(&q, more && has("Expect", "100-continue"))? {
        q.keep &= !more;
        return Ok(q);
    }
    if chunked {
        loop {
            let mut left = 1024;
            let l = line(r, &mut left)?;
            let n = usize::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| Bad::Status(400, "A chunk is malformed"))?;
            if n > most || q.body.len() + n > most {
                return Err(Bad::Status(413, "The request is too large"));
            }
            if n == 0 {
                // What follows the last chunk is not looked at.
                let mut left = HEAD;
                while !line(r, &mut left)?.is_empty() {}
                break;
            }
            let from = q.body.len();
            q.body.resize(from + n, 0);
            r.read_exact(&mut q.body[from..])?;
            let mut left = 8;
            if !line(r, &mut left)?.is_empty() {
                return Err(Bad::Status(400, "A chunk is malformed"));
            }
        }
    } else if let Some(n) = length {
        // As it comes: a length alone takes no memory.
        q.body.reserve(n.min(1 << 20));
        if r.by_ref().take(n as u64).read_to_end(&mut q.body)? < n {
            return Err(Bad::Closed);
        }
    }
    Ok(q)
}

/// Text with `%20` and the like.
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match s.get(i + 1..i + 3).filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, kind: &str, body: impl Into<Vec<u8>>) -> Response {
        Response { status, headers: vec![("Content-Type".into(), kind.into())], body: body.into() }
    }

    pub fn text(status: u16, s: impl Into<String>) -> Response {
        Response::new(status, "text/plain; charset=UTF-8", s.into())
    }

    pub fn with(mut self, name: &str, value: impl Into<String>) -> Response {
        // Nothing gets a line of its own through a value.
        let v: String = value.into().chars().map(|c| if c < ' ' { ' ' } else { c }).collect();
        self.headers.push((name.into(), v));
        self
    }

    /// Writes the answer; that to HEAD has no body.
    pub fn write(&self, w: &mut impl Write, keep: bool, head: bool) -> std::io::Result<()> {
        let mut s = format!("HTTP/1.1 {} {}\r\n", self.status, reason(self.status));
        for (k, v) in &self.headers {
            s += &format!("{k}: {v}\r\n");
        }
        if self.status != 204 {
            s += &format!("Content-Length: {}\r\n", self.body.len());
        }
        s += if keep { "Connection: keep-alive\r\n\r\n" } else { "Connection: close\r\n\r\n" };
        w.write_all(s.as_bytes())?;
        if !head && self.status != 204 {
            w.write_all(&self.body)?;
        }
        w.flush()
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &[u8]) -> Result<Request, Bad> {
        read(&mut &s[..], 100, &mut |_, _| Ok(true))
    }

    #[test]
    fn requests() {
        let q = parse(b"\r\npost /a%20b?x=1 HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nhelloGET").unwrap();
        assert_eq!((q.method.as_str(), q.path.as_str(), q.query.as_str(), &q.body[..], q.keep, q.header("host")), ("POST", "/a b", "x=1", &b"hello"[..], true, Some("h")));
        let q = parse(b"GET http://h/x HTTP/1.0\nA: b\n\n").unwrap();
        assert!(q.path == "/x" && !q.keep);
        let q = parse(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3;a=b\r\nabc\r\n2\r\nde\r\n0\r\nT: x\r\n\r\n").unwrap();
        assert!(q.body == b"abcde" && !q.keep);
        let status = |s: &[u8]| match parse(s) {
            Err(Bad::Status(n, _)) => n,
            Err(Bad::Closed) => 0,
            Ok(_) => 200,
        };
        assert_eq!(status(b""), 0);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab"), 0);
        assert_eq!(status(b"hello\r\n\r\n"), 400);
        assert_eq!(status(b"GET / HTTP/1.1\r\nbad\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 101\r\n\r\n"), 413);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"), 400);
        assert_eq!(status(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nff\r\n"), 413);
        assert_eq!(status(&[b"GET / HTTP/1.1\r\nA: ".to_vec(), vec![b'a'; 70_000]].concat()), 431);
    }

    #[test]
    fn answers() {
        let mut v = Vec::new();
        Response::text(200, "hi").with("A", "b\r\nC: d").write(&mut v, true, false).unwrap();
        let s = String::from_utf8(v).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n") && s.contains("A: b  C: d\r\n") && s.contains("Content-Length: 2\r\n") && s.ends_with("\r\n\r\nhi"));
    }
}
