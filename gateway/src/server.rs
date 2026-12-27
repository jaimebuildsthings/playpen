//! Starting the listeners and handing each connection to its handler.

use crate::api::{handle_api, set_token, tls_connector, State};
use crate::config::{is_client, validate, ClientRange, Config, Route};
use crate::proxy::{handle_proxy, Rules};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const MAX_CONNECTIONS: usize = 256;

/// Accept connections for ever, at most MAX_CONNECTIONS at a time.
fn listen<F, Fut>(listener: TcpListener, slots: Arc<Semaphore>, clients: Option<ClientRange>, handler: F)
where
    F: Fn(TcpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    if !is_client(clients, peer.ip()) {
                        continue; // not the agent's network
                    }
                    let Ok(permit) = slots.clone().try_acquire_owned() else {
                        continue; // full: drop the connection
                    };
                    let work = handler(stream);
                    tokio::spawn(async move {
                        work.await;
                        drop(permit);
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    });
}

/// Check the config and start the listeners it asks for. Returns their addresses.
pub(crate) async fn serve(
    mut config: Config,
    host: &str,
    api_port: u16,
    proxy_port: u16,
) -> std::io::Result<Vec<SocketAddr>> {
    let (upstream, service_upstream) =
        validate(&config).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let service = config.service.take().map(Route::from).zip(service_upstream);
    let rules = Arc::new(Rules {
        internet: config.internet,
        hosts: config.hosts.clone(),
    });
    set_token(config.token.clone());
    let clients = match &config.clients {
        Some(text) => Some(ClientRange::parse(text).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "clients must be an IPv4 range like 10.1.2.0/24",
            )
        })?),
        None => None,
    };
    // One limit shared by both listeners.
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let state = Arc::new(State {
        config,
        upstream,
        service,
        tls: tls_connector(),
    });
    let api = TcpListener::bind((host, api_port)).await?;
    let mut addrs = vec![api.local_addr()?];
    listen(api, slots.clone(), clients, move |stream| {
        handle_api(state.clone(), stream)
    });
    if rules.internet || !rules.hosts.is_empty() {
        let proxy = TcpListener::bind((host, proxy_port)).await?;
        addrs.push(proxy.local_addr()?);
        listen(proxy, slots, clients, move |stream| handle_proxy(rules.clone(), stream));
    }
    Ok(addrs)
}

/// End-to-end tests through real local sockets. Where those are not allowed
/// they print `NOT RUN` and pass without checking anything.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Service;
    use crate::http::read_head;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::timeout;

    /// A stand-in upstream that answers every request with `body`. Returns
    /// its port and everything it received, per connection, or None if local
    /// sockets are not allowed here.
    async fn fake_upstream(body: &'static str) -> Option<(u16, Arc<Mutex<Vec<String>>>)> {
        let upstream = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(e) => {
                assert!(std::env::var_os("CI").is_none(), "cannot open local sockets: {e}");
                eprintln!("NOT RUN: cannot open local sockets here ({e})");
                return None;
            }
        };
        let port = upstream.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = upstream.accept().await {
                let (head, mut rest) = read_head(&mut stream).await.unwrap();
                // Collect whatever else arrives shortly after the head.
                let mut chunk = [0u8; 4096];
                while let Ok(Ok(n)) = timeout(Duration::from_millis(300), stream.read(&mut chunk)).await {
                    if n == 0 {
                        break;
                    }
                    rest.extend_from_slice(&chunk[..n]);
                }
                record.lock().unwrap().push(format!(
                    "{}{}",
                    String::from_utf8_lossy(&head),
                    String::from_utf8_lossy(&rest)
                ));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        Some((port, seen))
    }

    /// Start a gateway with `config`, send `request` to its listener `index`
    /// and return the reply, once the upstream has had time to record it.
    async fn send(config: Config, index: usize, request: &str) -> String {
        let addrs = serve(config, "127.0.0.1", 0, 0).await.unwrap();
        let mut client = TcpStream::connect(addrs[index]).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        let _ = timeout(Duration::from_secs(10), client.read_to_end(&mut reply))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        String::from_utf8_lossy(&reply).to_string()
    }

    /// Send `request` to the gateway (listener `index`) in front of a fake
    /// upstream. Returns (reply, everything the upstream received per
    /// connection), or None if local sockets are not allowed here.
    async fn exchange(internet: bool, index: usize, request: &str) -> Option<(String, Vec<String>)> {
        let (port, seen) = fake_upstream("UPSTREAM").await?;
        let config = Config::for_test(format!("http://127.0.0.1:{port}"), internet);
        let reply = send(config, index, &request.replace("UPPORT", &port.to_string())).await;
        let seen = seen.lock().unwrap().clone();
        Some((reply, seen))
    }

    #[tokio::test]
    async fn forwards_and_swaps_the_key() {
        let request = "POST /v1/chat/completions HTTP/1.1\r\nHost: gateway.playpen:8080\r\n\
                       Authorization: Bearer from-agent\r\nX-Api-Key: from-agent\r\nContent-Length: 5\r\n\r\nhello";
        let Some((reply, seen)) = exchange(false, 0, request).await else {
            return;
        };
        assert!(reply.ends_with("UPSTREAM"), "{reply}");
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("Authorization: Bearer REAL-KEY"), "{}", seen[0]);
        assert!(seen[0].ends_with("\r\n\r\nhello"), "{}", seen[0]);
        assert!(!seen[0].contains("from-agent"));
        assert!(!seen[0].contains("gateway.playpen"));
    }

    #[tokio::test]
    async fn a_service_gets_its_own_paths_and_never_the_key() {
        let Some((provider, to_provider)) = fake_upstream("PROVIDER").await else {
            return;
        };
        let Some((service, to_service)) = fake_upstream("SERVICE").await else {
            return;
        };
        let config = || {
            let mut config = Config::for_test(format!("http://127.0.0.1:{provider}"), false);
            config.service = Some(Service {
                name: "images".to_string(),
                upstream: format!("http://127.0.0.1:{service}"),
                paths: vec!["/v1/images/generations".to_string()],
                host: Some("localhost:8368".to_string()),
            });
            config
        };
        // Under the provider's `/v1/` too, but one of the service's own.
        let request = "POST /v1/images/generations HTTP/1.1\r\nHost: x\r\n\
                       Authorization: Bearer from-agent\r\nContent-Length: 2\r\n\r\nhi";
        let reply = send(config(), 0, request).await;
        assert!(reply.ends_with("\r\n\r\nSERVICE"), "{reply}");
        let request = "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi";
        let reply = send(config(), 0, request).await;
        assert!(reply.ends_with("\r\n\r\nPROVIDER"), "{reply}");

        let to_service = to_service.lock().unwrap().clone();
        assert_eq!(to_service.len(), 1, "{to_service:?}");
        assert!(
            to_service[0].starts_with("POST /v1/images/generations "),
            "{}",
            to_service[0]
        );
        assert!(to_service[0].contains("Host: localhost:8368\r\n"), "{}", to_service[0]);
        assert!(to_service[0].ends_with("\r\n\r\nhi"), "{}", to_service[0]);
        assert!(!to_service[0].contains("Authorization"), "{}", to_service[0]);
        let to_provider = to_provider.lock().unwrap().clone();
        assert_eq!(to_provider.len(), 1, "{to_provider:?}");
        assert!(
            to_provider[0].contains("Authorization: Bearer REAL-KEY"),
            "{}",
            to_provider[0]
        );
    }

    #[tokio::test]
    async fn only_one_checked_request_reaches_the_upstream() {
        // A second request after the first one's body must never be forwarded.
        let request = "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi\
                       DELETE /api/delete HTTP/1.1\r\nHost: x\r\n\r\n";
        let Some((_, seen)) = exchange(false, 0, request).await else {
            return;
        };
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].ends_with("\r\n\r\nhi"), "{}", seen[0]);
        assert!(!seen[0].contains("DELETE"));
    }

    #[tokio::test]
    async fn refuses_other_paths_methods_and_framings() {
        for request in [
            "DELETE /api/delete HTTP/1.1\r\nHost: x\r\n\r\n",
            "GET /api/tags HTTP/1.1\r\nHost: x\r\n\r\n",
            "DELETE /v1/models/x HTTP/1.1\r\nHost: x\r\n\r\n",
            "TRACE /v1/models HTTP/1.1\r\nHost: x\r\n\r\n",
            "POST /v1/x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST /v1/x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            "POST /v1/x HTTP/1.1\r\nContent-Length: +1\r\n\r\na",
            "POST /v1/x HTTP/1.1\r\nA: b\nAuthorization: Bearer x\r\n\r\n",
        ] {
            let Some((reply, seen)) = exchange(false, 0, request).await else {
                return;
            };
            assert!(
                reply.starts_with("HTTP/1.1 403") || reply.starts_with("HTTP/1.1 400"),
                "{request} -> {reply}"
            );
            assert!(seen.is_empty(), "{request}");
            assert!(!reply.contains("REAL-KEY"));
        }
    }

    #[tokio::test]
    async fn no_forward_proxy_without_internet() {
        match serve(
            Config::for_test("http://127.0.0.1:1".to_string(), false),
            "127.0.0.1",
            0,
            0,
        )
        .await
        {
            Ok(addrs) => assert_eq!(addrs.len(), 1),
            Err(e) => {
                assert!(std::env::var_os("CI").is_none(), "cannot open local sockets: {e}");
                eprintln!("NOT RUN: cannot open local sockets here ({e})");
            }
        }
    }

    #[tokio::test]
    async fn forward_proxy_refuses_private_destinations() {
        for request in [
            "CONNECT 127.0.0.1:UPPORT HTTP/1.1\r\n\r\n",
            "CONNECT localhost:UPPORT HTTP/1.1\r\n\r\n",
            "CONNECT 192.168.127.254:22 HTTP/1.1\r\n\r\n",
            "CONNECT 100.100.100.100:53 HTTP/1.1\r\n\r\n",
            "CONNECT [::1]:UPPORT HTTP/1.1\r\n\r\n",
            "CONNECT gateway.playpen:22 HTTP/1.1\r\n\r\n",
            "GET http://127.0.0.1:UPPORT/ HTTP/1.1\r\n\r\n",
            "GET http://user@127.0.0.1:UPPORT/ HTTP/1.1\r\n\r\n",
            "GET http://10.0.0.1/ HTTP/1.1\r\n\r\n",
        ] {
            let Some((reply, seen)) = exchange(true, 1, request).await else {
                return;
            };
            assert!(
                reply.starts_with("HTTP/1.1 403") || reply.starts_with("HTTP/1.1 400"),
                "{request} -> {reply}"
            );
            assert!(seen.is_empty(), "{request}");
        }
    }
}
