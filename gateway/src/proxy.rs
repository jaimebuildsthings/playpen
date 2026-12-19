//! Port 3128: the forward proxy, for public IPv4 destinations only: any of
//! them with --internet, otherwise just the hosts the run was given.

use crate::http::{build_head, parse_port, read_request, respond, Head};
use crate::{API_PORT, CONNECT_TIMEOUT};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

const GATEWAY_HOST: &str = "gateway.playpen";

/// What the forward proxy may connect to.
pub(crate) struct Rules {
    /// Any public IPv4 address.
    pub(crate) internet: bool,
    /// Otherwise only these hosts, on port 443.
    pub(crate) hosts: Vec<String>,
}

impl Rules {
    fn allows(&self, host: &str, port: u16, tunnel: bool) -> bool {
        self.internet || (tunnel && port == 443 && self.hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(host)))
    }
}

/// True unless the address is a public IPv4 address.
fn is_blocked(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else {
        return true;
    };
    let [a, b, c, _] = ip.octets();
    ip.is_private()                         // 10/8, 172.16/12, 192.168/16
        || ip.is_loopback()                 // 127/8
        || ip.is_link_local()               // 169.254/16
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()                // 224/4
        || ip.is_documentation()
        || a == 0                           // 0/8
        || (a == 100 && (64..128).contains(&b)) // 100.64/10: carrier NAT, Tailscale
        || (a == 192 && b == 0 && c == 0)   // 192.0.0/24
        || (a == 198 && (18..20).contains(&b)) // 198.18/15
        || a >= 240 // 240/4
}

/// Addresses to really connect to for a proxy request, or why not.
async fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    if host == GATEWAY_HOST {
        return if port == API_PORT {
            Ok(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, API_PORT))])
        } else {
            Err("gateway port".to_string())
        };
    }
    if host.starts_with('[') || host.contains(':') {
        return Err("IPv6 is not supported".to_string());
    }
    let addrs: Vec<SocketAddr> = match host.parse::<Ipv4Addr>() {
        Ok(ip) => vec![SocketAddr::from((ip, port))],
        Err(_) => match timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port))).await {
            Ok(Ok(found)) => found.filter(SocketAddr::is_ipv4).collect(),
            _ => return Err("cannot resolve".to_string()),
        },
    };
    // Refuse if ANY address is private, so a name can't mix public and private.
    if addrs.is_empty() || addrs.iter().any(|addr| is_blocked(addr.ip())) {
        return Err("not a public address".to_string());
    }
    Ok(addrs)
}

/// host, port and (for plain HTTP) the path of a proxy request.
fn proxy_target(head: &Head) -> Option<(String, u16, Option<String>)> {
    if head.method == "CONNECT" {
        let (host, port) = head.target.rsplit_once(':')?;
        return Some((host.to_string(), parse_port(port)?, None));
    }
    let rest = head.target.strip_prefix("http://")?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest[i..].starts_with('/') => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest, "/".to_string()),
    };
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, parse_port(port)?),
        None => (authority, 80),
    };
    Some((host.to_string(), port, Some(path)))
}

/// Forward proxy: public IPv4 destinations only, and only those the rules allow.
pub(crate) async fn handle_proxy(rules: Arc<Rules>, mut client: TcpStream) {
    let Some((head, rest)) = read_request(&mut client).await else {
        return respond(&mut client, 400, "bad proxy request").await;
    };
    let Some((host, port, path)) = proxy_target(&head).filter(|(host, _, _)| !host.is_empty()) else {
        return respond(&mut client, 400, "bad proxy request").await;
    };
    if !rules.allows(&host, port, path.is_none()) {
        eprintln!("DENY proxy {host}:{port} (not an allowed host)");
        return respond(&mut client, 403, &format!("destination {host}:{port} is not allowed")).await;
    }
    let addrs = match resolve_public(&host, port).await {
        Ok(addrs) => addrs,
        Err(why) => {
            eprintln!("DENY proxy {host}:{port} ({why})");
            return respond(
                &mut client,
                403,
                &format!("destination {host}:{port} is blocked ({why})"),
            )
            .await;
        }
    };
    // Connect to an address that was checked, never to the name again.
    let mut upstream = None;
    for addr in addrs {
        if let Ok(Ok(stream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            upstream = Some(stream);
            break;
        }
    }
    let Some(mut upstream) = upstream else {
        return respond(&mut client, 502, &format!("cannot connect to {host}:{port}")).await;
    };
    eprintln!("ALLOW proxy {host}:{port}");
    let sent = match path {
        None => client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await,
        Some(path) => {
            let dropped = [
                "host",
                "connection",
                "keep-alive",
                "proxy-authorization",
                "proxy-connection",
            ];
            let mut headers: Vec<(String, String)> = head
                .headers
                .into_iter()
                .filter(|(name, _)| !dropped.contains(&name.to_ascii_lowercase().as_str()))
                .collect();
            let authority = if port == 80 {
                host.clone()
            } else {
                format!("{host}:{port}")
            };
            headers.push(("Host".to_string(), authority));
            headers.push(("Connection".to_string(), "close".to_string()));
            let mut request = build_head(&head.method, &path, &headers);
            request.extend_from_slice(&rest);
            upstream.write_all(&request).await
        }
    };
    if sent.is_ok() {
        // The tunnel ends when either side closes or fails.
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_internet_only_the_given_hosts_are_allowed_and_only_over_https() {
        let hosts = vec!["github.com".to_string(), "api.github.com".to_string()];
        let github = Rules { internet: false, hosts };
        assert!(github.allows("github.com", 443, true));
        assert!(github.allows("API.GitHub.com", 443, true));
        for (host, port, tunnel) in [
            ("github.com", 80, false),
            ("github.com", 22, true),
            ("github.com", 443, false),
            ("gist.github.com", 443, true),
            ("github.com.evil.example", 443, true),
            ("evilgithub.com", 443, true),
            ("140.82.112.3", 443, true),
            ("example.com", 443, true),
        ] {
            assert!(!github.allows(host, port, tunnel), "{host}:{port}");
        }
        let closed = Rules {
            internet: false,
            hosts: Vec::new(),
        };
        assert!(!closed.allows("github.com", 443, true));
        let open = Rules {
            internet: true,
            hosts: Vec::new(),
        };
        assert!(open.allows("example.com", 80, false));
    }

    #[test]
    fn private_addresses_are_blocked() {
        for addr in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "192.168.127.254",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.100",
            "100.127.255.254",
            "0.0.0.0",
            "224.0.0.251",
            "255.255.255.255",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "fd7a:115c:a1e0::1",
            "2606:4700:4700::1111",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_blocked(addr.parse().unwrap()), "{addr}");
        }
    }

    #[test]
    fn public_addresses_are_allowed() {
        for addr in [
            "1.1.1.1",
            "8.8.8.8",
            "140.82.112.3",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
        ] {
            assert!(!is_blocked(addr.parse().unwrap()), "{addr}");
        }
    }
}
