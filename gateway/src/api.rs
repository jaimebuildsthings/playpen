//! Port 8080: the reverse proxy to the one configured provider, and to the
//! service beside it, if there is one.

use crate::config::{Config, Route, Upstream};
use crate::http::{build_head, path_allowed, read_request, respond};
use crate::CONNECT_TIMEOUT;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

/// Largest request body forwarded to a provider (prompts with images).
const MAX_BODY: u64 = 256 * 1024 * 1024;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

const API_METHODS: &[&str] = &["GET", "HEAD", "POST"];

/// Request headers the reverse proxy never forwards.
const DROP_HEADERS: &[&str] = &[
    "host",
    "authorization",
    "x-api-key",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "expect",
    "upgrade",
    "te",
    "trailer",
    "transfer-encoding",
    "content-length",
];

/// What every reverse-proxy connection shares.
pub(crate) struct State {
    pub(crate) config: Config,
    pub(crate) upstream: Upstream,
    /// The service, as a route with no key, and where it is.
    pub(crate) service: Option<(Route, Upstream)>,
    pub(crate) tls: TlsConnector,
}

/// Where the agent asks for the run's token.
const TOKEN_PATH: &str = "/playpen/token";

/// The token currently handed out, if this run has one.
static TOKEN: RwLock<Option<String>> = RwLock::new(None);

pub(crate) fn set_token(token: Option<String>) {
    *TOKEN.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = token;
}

async fn send_token(client: &mut TcpStream) {
    let token = TOKEN.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    let Some(token) = token else {
        return respond(client, 403, "this run has no token").await;
    };
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{token}",
        token.len()
    );
    // Best effort: the client may already be gone.
    let _ = timeout(CONNECT_TIMEOUT, client.write_all(reply.as_bytes())).await;
    let _ = client.shutdown().await;
}

/// Where the agent asks for a task pane, `POST /playpen/task/<id>/<name>`,
/// or for one in a tab of its own, `POST /playpen/tab/<id>/<name>`.
const TASK_PREFIXES: [(&str, &str); 2] = [("/playpen/task/", "task"), ("/playpen/tab/", "tab")];
/// The most task panes one run may ask for.
const MAX_TASKS: u32 = 16;
static TASKS: AtomicU32 = AtomicU32::new(0);

/// The `<id>/<name>` of a task request: 16 hex digits and a short plain
/// name. Both end up on a command line on the launcher's machine.
fn parse_task(rest: &str) -> Option<(&str, &str)> {
    let (id, name) = rest.split_once('/')?;
    let hex = id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let plain = (1..=32).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (hex && plain).then_some((id, name))
}

/// Pass a request for a task pane on to the launcher, as a line on stdout.
async fn start_task(client: &mut TcpStream, enabled: bool, kind: &str, rest: &str) {
    if !enabled {
        return respond(client, 403, "task panes are off for this run").await;
    }
    let Some((id, name)) = parse_task(rest) else {
        return respond(client, 400, "bad task id or name").await;
    };
    if TASKS.fetch_add(1, Ordering::SeqCst) >= MAX_TASKS {
        eprintln!("DENY task {name}: too many");
        return respond(client, 403, "this run has asked for all the task panes it may").await;
    }
    println!("{kind} {id} {name}");
    let reply =
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 8\r\nConnection: close\r\n\r\nstarted\n";
    // Best effort: the client may already be gone.
    let _ = timeout(CONNECT_TIMEOUT, client.write_all(reply.as_bytes())).await;
    let _ = client.shutdown().await;
}

pub(crate) fn tls_connector() -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // ring is used because it builds in the small Alpine image without cmake.
    #[expect(deprecated, reason = "rustls marks default_provider deprecated; it still works")]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS defaults")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

/// Send one request (head, then exactly `length` body bytes) and relay the
/// response. Nothing else the client sends reaches the upstream.
async fn exchange<S>(client: &mut TcpStream, upstream: S, head: &[u8], mut body: Vec<u8>, length: u64) -> Option<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut upstream_read, mut upstream_write) = tokio::io::split(upstream);
    let (mut client_read, mut client_write) = client.split();
    body.truncate(length.min(body.len() as u64) as usize);
    let remaining = length - body.len() as u64;
    let upload = async {
        upstream_write.write_all(head).await.ok()?;
        upstream_write.write_all(&body).await.ok()?;
        let copied = tokio::io::copy(&mut (&mut client_read).take(remaining), &mut upstream_write)
            .await
            .ok()?;
        upstream_write.flush().await.ok()?;
        (copied == remaining).then_some(())
    };
    timeout(UPLOAD_TIMEOUT, upload).await.ok()??;
    // Relay the response. If the client goes away or sends anything more,
    // stop: that cancels the request upstream.
    let mut extra = [0u8; 1];
    tokio::select! {
        done = tokio::io::copy(&mut upstream_read, &mut client_write) => {
            done.ok()?;
            let _ = client_write.shutdown().await;
        }
        _ = client_read.read(&mut extra) => {}
    }
    Some(())
}

/// Reverse proxy to the one configured provider, or to the service for its
/// own paths.
pub(crate) async fn handle_api(state: Arc<State>, mut client: TcpStream) {
    let Some((head, rest)) = read_request(&mut client).await else {
        return respond(&mut client, 400, "bad request").await;
    };
    if head.method == "GET" && head.target == TOKEN_PATH {
        return send_token(&mut client).await;
    }
    let task = TASK_PREFIXES
        .iter()
        .find_map(|(prefix, kind)| Some((*kind, head.target.strip_prefix(prefix)?)));
    if let Some((kind, rest)) = task.filter(|_| head.method == "POST") {
        return start_task(&mut client, state.config.tasks, kind, rest).await;
    }
    let (route, target) = match &state.service {
        Some((service, at)) if path_allowed(&head.target, &service.paths) => (service, at),
        _ => (&state.config.route, &state.upstream),
    };
    let path = head.target.split('?').next().unwrap_or("").to_string();
    if !API_METHODS.contains(&head.method.as_str()) || !path_allowed(&head.target, &route.paths) {
        eprintln!("DENY api {} {path}", head.method);
        return respond(
            &mut client,
            403,
            &format!("request not allowed for provider {}", route.name),
        )
        .await;
    }

    // Work out the body length ourselves; chunked bodies are not accepted.
    let named = |name: &'static str| head.headers.iter().filter(move |(n, _)| n.eq_ignore_ascii_case(name));
    if named("transfer-encoding").next().is_some() || named("content-length").count() > 1 {
        return respond(&mut client, 400, "send the body with one Content-Length header").await;
    }
    let length = match named("content-length").next() {
        None => 0,
        Some((_, value)) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
            match value.parse::<u64>() {
                Ok(length) if length <= MAX_BODY => length,
                _ => return respond(&mut client, 400, "request body too large").await,
            }
        }
        Some(_) => return respond(&mut client, 400, "bad Content-Length").await,
    };

    // Drop hop-by-hop and credential headers, including any the client
    // nominated in Connection, then add our own.
    let auth = route.auth_header.as_deref().zip(route.auth_format.as_deref());
    let mut drop: Vec<String> = DROP_HEADERS.iter().map(|h| h.to_string()).collect();
    drop.extend(
        named("connection")
            .flat_map(|(_, v)| v.split(','))
            .map(|t| t.trim().to_ascii_lowercase()),
    );
    drop.extend(auth.map(|(header, _)| header.to_ascii_lowercase()));
    let mut headers: Vec<(String, String)> = head
        .headers
        .iter()
        .filter(|(name, _)| !drop.contains(&name.to_ascii_lowercase()))
        .cloned()
        .collect();
    headers.push(("Host".to_string(), target.authority.clone()));
    headers.push(("Connection".to_string(), "close".to_string()));
    headers.push(("Content-Length".to_string(), length.to_string()));
    if let (Some((header, format)), Some(key)) = (auth, &state.config.key) {
        headers.push((header.to_string(), format.replace("{}", key)));
    }
    for (name, value) in &route.append {
        append_header(&mut headers, name, value);
    }
    let request = build_head(&head.method, &head.target, &headers);

    let unreachable = |error: String| {
        eprintln!("FAIL api upstream {} ({error})", route.name);
        format!(
            "cannot reach {} at {} ({error}). Is it running?",
            route.name, route.upstream
        )
    };
    let address = (target.host.as_str(), target.port);
    let upstream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => return respond(&mut client, 502, &unreachable(e.to_string())).await,
        Err(_) => return respond(&mut client, 502, &unreachable("timed out".to_string())).await,
    };
    if target.tls {
        let Ok(name) = ServerName::try_from(target.host.clone()) else {
            return respond(&mut client, 502, "bad upstream host").await;
        };
        let upstream = match timeout(CONNECT_TIMEOUT, state.tls.connect(name, upstream)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return respond(&mut client, 502, &unreachable(e.to_string())).await,
            Err(_) => return respond(&mut client, 502, &unreachable("timed out".to_string())).await,
        };
        eprintln!("ALLOW api {} {path}", head.method);
        exchange(&mut client, upstream, &request, rest, length).await;
    } else {
        eprintln!("ALLOW api {} {path}", head.method);
        exchange(&mut client, upstream, &request, rest, length).await;
    }
}

/// Add `value` to the comma-separated header `name`, keeping what the client
/// sent in it.
fn append_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    let mut items: Vec<String> = Vec::new();
    headers.retain(|(header, sent)| {
        let same = header.eq_ignore_ascii_case(name);
        if same {
            items.extend(
                sent.split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty()),
            );
        }
        !same
    });
    if !items.iter().any(|item| item == value) {
        items.push(value.to_string());
    }
    headers.push((name.to_string(), items.join(",")));
}

#[cfg(test)]
mod tests {
    use super::{append_header, parse_task};

    #[test]
    fn task_requests_are_plain() {
        assert_eq!(
            parse_task("0123456789abcdef/fix-login_2"),
            Some(("0123456789abcdef", "fix-login_2"))
        );
        for bad in [
            "0123456789abcdef/",
            "0123456789abcdef/a b",
            "0123456789abcdef/a;b",
            "0123456789abcdef/-x",
            "0123456789abcdef/a/b",
            "0123456789ABCDEF/a",
            "0123/a",
            "0123456789abcdef",
            "0123456789abcdef/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert_eq!(parse_task(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_value_is_added_to_what_the_client_sent() {
        let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
        let mut headers = vec![
            pair("Anthropic-Beta", "a, b"),
            pair("X", "1"),
            pair("anthropic-beta", "c"),
        ];
        append_header(&mut headers, "anthropic-beta", "oauth");
        assert_eq!(headers, [pair("X", "1"), pair("anthropic-beta", "a,b,c,oauth")]);
        append_header(&mut headers, "anthropic-beta", "oauth");
        assert_eq!(headers[1].1, "a,b,c,oauth");
        let mut none = vec![];
        append_header(&mut none, "anthropic-beta", "oauth");
        assert_eq!(none, [pair("anthropic-beta", "oauth")]);
    }
}
