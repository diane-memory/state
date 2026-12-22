//! One HTTP request to a State server on this machine, over a plain socket: a hook makes one on
//! every step of an agent, so it must start in about a millisecond, never block the agent and never
//! fail loudly. Shared by `state` and the tiny `state-hook` binary: standard library only.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub struct Answer {
    pub status: u16,
    pub body: String,
}

/// `http://host:port/w/ws` → ("host:port", "/w/ws")
pub fn split(url: &str) -> (String, String) {
    let rest = url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/');
    match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), String::new()),
    }
}

/// POST JSON to `path` under `url`; `headers` are whole lines, each with its line end. None: no
/// whole answer within `ms` (nobody there: within 300).
pub fn post(url: &str, path: &str, headers: &str, body: &[u8], ms: u64) -> Option<Answer> {
    let (host, prefix) = split(url);
    let addr = host.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(ms.min(300))).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(ms)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(ms)));
    let _ = s.set_nodelay(true);
    let mut request = format!("POST {prefix}{path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    request.extend_from_slice(body);
    s.write_all(&request).ok()?;
    let mut answer = Vec::new();
    // (an error at the end does not matter when the answer says itself that it is whole)
    let ended = s.read_to_end(&mut answer).is_ok();
    parse(&answer, ended)
}

/// `ended`: the server closed the connection, which is the end of an answer that does not say its
/// length.
fn parse(answer: &[u8], ended: bool) -> Option<Answer> {
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let (head, body) = (String::from_utf8_lossy(&answer[..end]).to_ascii_lowercase(), &answer[end + 4..]);
    let status = head.strip_prefix("http/1.1 ")?.get(..3)?.parse().ok()?;
    let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|n| n.trim().parse::<usize>().ok());
    let body = if head.contains("transfer-encoding: chunked") {
        dechunk(body)?
    } else if length.map_or(ended, |n| n <= body.len()) {
        body.to_vec()
    } else {
        return None;
    };
    Some(Answer { status, body: String::from_utf8_lossy(&body).into() })
}

/// The chunks joined; None when the last one, of size 0, is missing.
fn dechunk(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = rest.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..line]).ok()?.trim(), 16).ok()?;
        if size == 0 {
            return Some(out);
        }
        rest = &rest[line + 2..];
        out.extend_from_slice(rest.get(..size)?);
        rest = rest[size..].strip_prefix(b"\r\n")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_whole_or_none() {
        let of = |s: &str| parse(s.as_bytes(), true).map(|a| (a.status, a.body));
        assert_eq!(of("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"), Some((200, "{}".into())));
        assert_eq!(of("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), Some((200, String::new())));
        assert_eq!(of("HTTP/1.1 404 Not Found\r\n\r\nno"), Some((404, "no".into())));
        assert_eq!(of("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), Some((200, "abcde".into())));
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        for cut in ["", "HTTP/1.1 200 OK\r\nContent-Le", "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{\"hookS", "SSH-2.0\r\n\r\n", chunked, &format!("{chunked}3\r\nabc\r\n"), &format!("{chunked}3\r\nabc\r\n9\r\n{{\"hookS")] {
            assert_eq!(of(cut), None, "{cut}");
        }
        // one that does not say its length ends with the connection
        assert!(parse(b"HTTP/1.1 200 OK\r\n\r\n{\"hookS", false).is_none());
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", false).is_some());
        assert_eq!(split("http://127.0.0.1:7777/w/shop/"), ("127.0.0.1:7777".into(), "/w/shop".into()));
        assert_eq!(split("http://127.0.0.1:7777"), ("127.0.0.1:7777".into(), String::new()));
    }
}
