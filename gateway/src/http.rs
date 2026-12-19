//! Strict HTTP/1 request heads: reading, parsing, checking and rebuilding
//! them, and the gateway's own error replies.

use crate::CONNECT_TIMEOUT;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const MAX_HEAD: usize = 65536;

pub(crate) struct Head {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: Vec<(String, String)>,
}

pub(crate) fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

pub(crate) fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|port| *port != 0)
}

/// True if the request target is a plain path under an allowed prefix.
/// Only unreserved characters are accepted, so there is no encoding for an
/// upstream to decode differently.
pub(crate) fn path_allowed(target: &str, prefixes: &[String]) -> bool {
    let path = target.split('?').next().unwrap_or("");
    if !path.starts_with('/') || path.contains("//") || path.contains("/.") {
        return false;
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._~:@/-".contains(&b))
    {
        return false;
    }
    prefixes.iter().any(|prefix| {
        if prefix.ends_with('/') {
            path.starts_with(prefix.as_str())
        } else {
            path == prefix
                || path
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        }
    })
}

/// Parse a request head strictly. Anything unusual is refused, so the
/// upstream can never read the request differently from how it was checked.
pub(crate) fn parse_head(head: &[u8]) -> Option<Head> {
    let text = std::str::from_utf8(head).ok()?.strip_suffix("\r\n\r\n")?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    let printable = |text: &str| text.bytes().all(|b| (0x20..0x7f).contains(&b) || b == b'\t');
    let mut parts = first.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !is_token(method) || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return None;
    }
    if target.is_empty() || target.contains('#') || !target.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':')?;
        if !is_token(name) || !printable(value) {
            return None;
        }
        headers.push((name.to_string(), value.trim_matches([' ', '\t']).to_string()));
    }
    Some(Head {
        method: method.to_string(),
        target: target.to_string(),
        headers,
    })
}

pub(crate) fn build_head(method: &str, target: &str, headers: &[(String, String)]) -> Vec<u8> {
    let mut out = format!("{method} {target} HTTP/1.1\r\n");
    for (name, value) in headers {
        out += &format!("{name}: {value}\r\n");
    }
    out += "\r\n";
    out.into_bytes()
}

/// Read up to the end of the request head. Returns (head, bytes after it).
pub(crate) async fn read_head(stream: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = data.split_off(end + 4);
            return Some((data, rest));
        }
        if data.len() > MAX_HEAD {
            return None;
        }
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
}

pub(crate) async fn read_request(stream: &mut TcpStream) -> Option<(Head, Vec<u8>)> {
    let (head, rest) = timeout(Duration::from_secs(30), read_head(stream)).await.ok()??;
    Some((parse_head(&head)?, rest))
}

/// Send the gateway's own reply and close the connection.
pub(crate) async fn respond(stream: &mut TcpStream, code: u16, text: &str) {
    let reason = match code {
        403 => "Forbidden",
        502 => "Bad Gateway",
        _ => "Bad Request",
    };
    let body = format!("playpen gateway: {text}\n");
    let reply = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // Best effort: the client may already be gone.
    let _ = timeout(CONNECT_TIMEOUT, stream.write_all(reply.as_bytes())).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn paths() {
        let ollama = strings(&["/v1/"]);
        for ok in ["/v1/chat/completions", "/v1/models?x=1", "/v1/models/qwen3.8:27b"] {
            assert!(path_allowed(ok, &ollama), "{ok}");
        }
        for bad in [
            "/api/delete",
            "/api/pull",
            "/",
            "/v1",
            "/v1/../api/delete",
            "/v1/%2e%2e/api/delete",
            "/v1//api",
            "http://evil/v1/x",
            "/v1/..%2Fapi",
            "/V1/models",
            "/v1/%252e%252e/api",
            "/v1/x;y",
            "/v1/.hidden",
            "/v1/a\\b",
            "*",
            "",
        ] {
            assert!(!path_allowed(bad, &ollama), "{bad}");
        }
        let cloud = strings(&["/api/v1/chat/completions", "/api/v1/models"]);
        for ok in ["/api/v1/chat/completions", "/api/v1/models", "/api/v1/models/user"] {
            assert!(path_allowed(ok, &cloud), "{ok}");
        }
        for bad in ["/api/v1/keys", "/api/v1/credits", "/api/v1/modelsx", "/api/v1/"] {
            assert!(!path_allowed(bad, &cloud), "{bad}");
        }
    }

    #[test]
    fn heads_are_parsed_strictly() {
        let ok = parse_head(b"POST /v1/x?a=b HTTP/1.1\r\nHost: h\r\nX-Thing:  v \r\n\r\n").unwrap();
        assert_eq!((ok.method.as_str(), ok.target.as_str()), ("POST", "/v1/x?a=b"));
        assert_eq!(ok.headers[1], ("X-Thing".to_string(), "v".to_string()));
        for bad in [
            &b"POST /v1/x HTTP/1.1\r\nA: b\nAuthorization: Bearer x\r\n\r\n"[..], // bare LF
            b"POST /v1/x HTTP/1.1\r\nA: b\rC: d\r\n\r\n",                         // bare CR
            b"POST /v1/x HTTP/1.1\r\nA: b\r\n folded\r\n\r\n",                    // folded header
            b"POST /v1/x HTTP/1.1\r\nA b: c\r\n\r\n",                             // space in name
            b"POST /v1/x HTTP/1.1\r\nNoColon\r\n\r\n",
            b"POST /v1/x  HTTP/1.1\r\n\r\n", // two spaces
            b"POST /v1/x HTTP/2.0\r\n\r\n",
            b"POST /v1/x#frag HTTP/1.1\r\n\r\n",
            b"PO ST /v1/x HTTP/1.1\r\n\r\n",
            b"POST /v1/\xc3\xa9 HTTP/1.1\r\n\r\n", // not ASCII
            b"POST /v1/x HTTP/1.1\r\nA: \x00\r\n\r\n",
        ] {
            assert!(parse_head(bad).is_none(), "{}", String::from_utf8_lossy(bad));
        }
    }
}
