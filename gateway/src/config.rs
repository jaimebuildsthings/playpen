//! The configuration sent on stdin, and the checks it must pass before
//! anything is served.

use crate::http::{is_token, parse_port, path_allowed};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) route: Route,
    /// A second upstream, such as an image server on the user's machine.
    /// Its paths are matched first: they may lie under the route's.
    pub(crate) service: Option<Service>,
    pub(crate) key: Option<String>,
    #[serde(default)]
    pub(crate) internet: bool,
    /// Only peers in this IPv4 range (a.b.c.d/n) are served.
    pub(crate) clients: Option<String>,
    /// Hosts the forward proxy connects to (port 443 only) when `internet`
    /// is off. With none, and no `internet`, there is no forward proxy.
    #[serde(default)]
    pub(crate) hosts: Vec<String>,
    /// A short-lived token given to the agent when it asks for it. Lines
    /// on stdin after the config replace it.
    pub(crate) token: Option<String>,
    /// Let the agent ask the launcher for task panes.
    #[serde(default)]
    pub(crate) tasks: bool,
}

/// The one model provider the reverse proxy forwards to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub(crate) name: String,
    pub(crate) upstream: String,
    pub(crate) paths: Vec<String>,
    pub(crate) auth_header: Option<String>,
    pub(crate) auth_format: Option<String>,
    /// Values the gateway adds to comma-separated request headers, by header.
    #[serde(default)]
    pub(crate) append: BTreeMap<String, String>,
}

/// An upstream that is forwarded to as it is: it gets no key and no added
/// headers, so it can't be given the provider's.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Service {
    pub(crate) name: String,
    pub(crate) upstream: String,
    pub(crate) paths: Vec<String>,
    /// host[:port] to send as the Host header instead of the upstream's, for
    /// a server that takes only some names, such as sd-server, which refuses
    /// any but `localhost` and IP addresses against DNS rebinding.
    pub(crate) host: Option<String>,
}

impl From<Service> for Route {
    fn from(service: Service) -> Route {
        Route {
            name: service.name,
            upstream: service.upstream,
            paths: service.paths,
            auth_header: None,
            auth_format: None,
            append: BTreeMap::new(),
        }
    }
}

/// A line on stdin after the config: the token to hand out from now on.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenUpdate {
    pub(crate) token: String,
}

/// Where the provider is, parsed from `Route::upstream`.
pub(crate) struct Upstream {
    pub(crate) tls: bool,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// What goes in the Host header.
    pub(crate) authority: String,
}

/// An IPv4 range.
#[derive(Clone, Copy)]
pub(crate) struct ClientRange {
    network: u32,
    mask: u32,
}

impl ClientRange {
    /// Parse `a.b.c.d/n`, with n from 1 to 32.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (addr, bits) = text.split_once('/')?;
        let addr: Ipv4Addr = addr.parse().ok()?;
        let bits: u32 = bits.parse().ok().filter(|b| (1..=32).contains(b))?;
        let mask = u32::MAX << (32 - bits);
        Some(Self {
            network: u32::from(addr) & mask,
            mask,
        })
    }
}

/// True if `peer` may be served. Without a range, every peer may.
pub(crate) fn is_client(clients: Option<ClientRange>, peer: IpAddr) -> bool {
    match (clients, peer) {
        (None, _) => true,
        (Some(ClientRange { network, mask }), IpAddr::V4(ip)) => u32::from(ip) & mask == network,
        _ => false,
    }
}

/// Parse scheme://host[:port], nothing more.
fn parse_upstream(url: &str) -> Option<Upstream> {
    let (scheme, authority) = url.split_once("://")?;
    let tls = match scheme {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, parse_port(port)?),
        None => (authority, if tls { 443 } else { 80 }),
    };
    let plain = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b));
    plain.then(|| Upstream {
        tls,
        host: host.to_string(),
        port,
        authority: authority.to_string(),
    })
}

/// Where an upstream is, if its address and allowed paths are usable.
fn check_upstream(url: &str, paths: &[String]) -> Result<Upstream, String> {
    let upstream = parse_upstream(url).ok_or("upstream must be scheme://host[:port]")?;
    if paths.is_empty() {
        return Err("no allowed paths".to_string());
    }
    for path in paths {
        let body = path.trim_end_matches('/');
        if body.is_empty() || !path_allowed(body, &[body.to_string()]) {
            return Err(format!("bad allowed path {path:?}"));
        }
    }
    Ok(upstream)
}

/// Where the service's upstream is, with the Host header it is sent.
fn check_service(service: &Service) -> Result<Upstream, String> {
    let mut upstream = check_upstream(&service.upstream, &service.paths)?;
    if let Some(host) = &service.host {
        let named = parse_upstream(&format!("http://{host}")).ok_or("host must be host[:port]")?;
        upstream.authority = named.authority;
    }
    Ok(upstream)
}

/// Refuse to start on a config that would not filter as intended. Returns
/// where the route's upstream is, and the service's.
pub(crate) fn validate(config: &Config) -> Result<(Upstream, Option<Upstream>), String> {
    let route = &config.route;
    let upstream = check_upstream(&route.upstream, &route.paths)?;
    let service = match &config.service {
        Some(service) => Some(check_service(service).map_err(|e| format!("service: {e}"))?),
        None => None,
    };
    let clean = |text: &str| text.bytes().all(|b| (0x20..0x7f).contains(&b));
    match (&route.auth_header, &route.auth_format) {
        (None, None) => {}
        (Some(header), Some(format)) => {
            if !is_token(header) || !format.contains("{}") || !clean(format) {
                return Err("bad auth_header or auth_format".to_string());
            }
            match &config.key {
                Some(key) if !key.is_empty() && clean(key) => {}
                _ => return Err("the provider needs a key but none usable was given".to_string()),
            }
        }
        _ => return Err("auth_header and auth_format go together".to_string()),
    }
    let hostname = |host: &String| {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    };
    if !config.hosts.iter().all(hostname) {
        return Err("bad proxy host".to_string());
    }
    if config
        .token
        .as_ref()
        .is_some_and(|token| token.is_empty() || !clean(token))
    {
        return Err("bad token".to_string());
    }
    for (header, value) in &route.append {
        if !is_token(header) || value.is_empty() || value.contains(',') || !clean(value) {
            return Err(format!("bad appended header {header:?}"));
        }
    }
    Ok((upstream, service))
}

#[cfg(test)]
impl Config {
    /// A valid config for tests: one keyed provider allowed on `/v1/`.
    pub(crate) fn for_test(upstream: String, internet: bool) -> Self {
        Config {
            route: Route {
                name: "test".to_string(),
                upstream,
                paths: vec!["/v1/".to_string()],
                auth_header: Some("Authorization".to_string()),
                auth_format: Some("Bearer {}".to_string()),
                append: BTreeMap::new(),
            },
            service: None,
            key: Some("REAL-KEY".to_string()),
            internet,
            clients: None,
            hosts: Vec::new(),
            token: None,
            tasks: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_launcher_config_is_accepted_and_unknown_settings_are_not() {
        let route =
            r#""route":{"name":"x","upstream":"http://h:1","paths":["/v1/"],"auth_header":null,"auth_format":null}"#;
        let full = format!(r#"{{{route},"key":null,"internet":false,"clients":"10.0.0.0/24"}}"#);
        assert!(serde_json::from_str::<Config>(&full).is_ok());
        let extra = format!(r#"{{{route},"key":null,"internets":true}}"#);
        assert!(serde_json::from_str::<Config>(&extra).is_err());
        let appended = full.replace(
            r#""auth_format":null"#,
            r#""auth_format":null,"append":{"anthropic-beta":"oauth-2025-04-20"}"#,
        );
        assert!(serde_json::from_str::<Config>(&appended).is_ok_and(|c| validate(&c).is_ok()));
        let bad = appended.replace("oauth-2025-04-20", "a,b");
        assert!(serde_json::from_str::<Config>(&bad).is_ok_and(|c| validate(&c).is_err()));
        let github = full.replace(r#""clients""#, r#""hosts":["github.com"],"token":"ghs_abc","clients""#);
        assert!(serde_json::from_str::<Config>(&github).is_ok_and(|c| validate(&c).is_ok()));
        let bad_host = github.replace("github.com", "github.com/x");
        assert!(serde_json::from_str::<Config>(&bad_host).is_ok_and(|c| validate(&c).is_err()));
        assert!(serde_json::from_str::<TokenUpdate>(r#"{"token":"t"}"#).is_ok());
        assert!(serde_json::from_str::<TokenUpdate>(r#"{"token":"t","key":"k"}"#).is_err());
        let service = full.replace(
            r#""key":null"#,
            r#""service":{"name":"images","upstream":"http://h:2","paths":["/v1/images/generations"]},"key":null"#,
        );
        assert!(serde_json::from_str::<Config>(&service).is_ok_and(|c| validate(&c).is_ok()));
        // A service has nothing to send a key or added headers with.
        for extra in [r#""auth_header":"Authorization""#, r#""append":{"x":"y"}"#] {
            let keyed = service.replace(
                r#""paths":["/v1/images/generations"]"#,
                &format!(r#""paths":["/v1/images/generations"],{extra}"#),
            );
            assert!(serde_json::from_str::<Config>(&keyed).is_err(), "{extra}");
        }
        let nested = r#"{"route":{"name":"x","upstream":"http://h:1","paths":["/v1/"],"path":"/"},"key":null}"#;
        assert!(serde_json::from_str::<Config>(nested).is_err());
    }

    #[test]
    fn only_the_agent_network_is_served() {
        let range = ClientRange::parse("10.89.3.0/24");
        assert!(range.is_some());
        assert!(is_client(range, "10.89.3.7".parse().unwrap()));
        for other in ["10.89.4.7", "10.88.0.1", "192.168.127.1", "127.0.0.1", "::1"] {
            assert!(!is_client(range, other.parse().unwrap()), "{other}");
        }
        assert!(is_client(None, "127.0.0.1".parse().unwrap()));
        for bad in ["", "10.0.0.0", "10.0.0.0/0", "10.0.0.0/33", "x/8", "fd00::/8"] {
            assert!(ClientRange::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_service_is_sent_the_host_it_asks_for() {
        let mut config = Config::for_test("http://127.0.0.1:1".to_string(), false);
        config.service = Some(Service {
            name: "images".to_string(),
            upstream: "http://host.containers.internal:8368".to_string(),
            paths: strings(&["/v1/images/generations"]),
            host: Some("localhost:8368".to_string()),
        });
        let (route, service) = validate(&config).unwrap();
        let service = service.unwrap();
        assert_eq!(
            (service.host.as_str(), service.port),
            ("host.containers.internal", 8368)
        );
        assert_eq!(service.authority, "localhost:8368");
        assert_eq!(route.authority, "127.0.0.1:1");
        config.service.as_mut().unwrap().host = None;
        assert_eq!(
            validate(&config).unwrap().1.unwrap().authority,
            "host.containers.internal:8368"
        );
    }

    #[test]
    fn bad_configs_are_refused() {
        assert!(validate(&Config::for_test("http://127.0.0.1:1".to_string(), false)).is_ok());
        fn service(upstream: &str, paths: &[&str]) -> Option<Service> {
            Some(Service {
                name: "images".to_string(),
                upstream: upstream.to_string(),
                paths: strings(paths),
                host: None,
            })
        }
        fn named(host: &str) -> Option<Service> {
            Some(Service {
                host: Some(host.to_string()),
                ..service("http://host:1", &["/v1/images/generations"]).unwrap()
            })
        }
        let broken: [fn(&mut Config); 14] = [
            |c| c.route.paths = vec![],
            |c| c.route.paths = strings(&[""]),
            |c| c.route.paths = strings(&["/"]),
            |c| c.route.paths = strings(&["v1/"]),
            |c| c.route.upstream = "http://host/base".to_string(),
            |c| c.route.upstream = "ftp://host".to_string(),
            |c| c.route.auth_format = Some("Bearer".to_string()),
            |c| c.key = None,
            |c| c.key = Some("a\r\nX: y".to_string()),
            |c| c.service = service("http://host/base", &["/v1/images/generations"]),
            |c| c.service = service("http://host:1", &["/"]),
            |c| c.service = named("localhost:8368\r\nX: y"),
            |c| c.service = named("localhost/x"),
            |c| c.service = named(""),
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut config = Config::for_test("http://127.0.0.1:1".to_string(), false);
            change(&mut config);
            assert!(validate(&config).is_err(), "case {index}");
        }
    }
}
