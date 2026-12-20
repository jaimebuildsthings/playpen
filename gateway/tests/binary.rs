//! The gateway program itself, run as `pen` runs it: config on stdin, then
//! real connections to its two ports.
//!
//! Where those ports can't be opened, the tests that need them print
//! `NOT RUN` and pass; in CI they fail instead.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const GATEWAY: &str = env!("CARGO_BIN_EXE_playpen-gateway");
const KEY: &str = "sk-FAKE-GATEWAY-KEY-8812";

/// The ports are fixed, so one gateway runs at a time.
static PORTS: Mutex<()> = Mutex::new(());

fn spawn() -> Child {
    Command::new(GATEWAY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

struct Gateway {
    child: Child,
    stdout: BufReader<ChildStdout>,
    _ports: MutexGuard<'static, ()>,
}

impl Gateway {
    /// Start it with this config, or None if its ports can't be used here.
    fn start(config: &str) -> Option<Gateway> {
        let ports = PORTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for port in [8080, 3128] {
            if let Err(error) = TcpListener::bind(("0.0.0.0", port)) {
                assert!(std::env::var_os("CI").is_none(), "cannot listen on {port}: {error}");
                eprintln!("NOT RUN: cannot listen on {port} here ({error})");
                return None;
            }
        }
        let mut child = spawn();
        writeln!(child.stdin.as_mut().unwrap(), "{config}").unwrap();
        let mut gateway = Gateway {
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            _ports: ports,
        };
        assert_eq!(gateway.line(), "ready");
        Some(gateway)
    }

    /// The next line it prints for the launcher.
    fn line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        line.trim_end().to_string()
    }

    fn send(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    /// Close its stdin, as `pen` does when the run ends. Returns its log.
    fn stop(mut self) -> String {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
        let mut log = String::new();
        self.child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
        log
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Send a request and return everything that comes back.
fn ask(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    // The gateway may close before all of it is sent.
    let _ = stream.write_all(format!("{request}\r\n\r\n").as_bytes());
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).to_string()
}

fn token() -> String {
    let reply = ask(8080, "GET /playpen/token HTTP/1.1");
    reply.split_once("\r\n\r\n").map_or("", |(_, body)| body).to_string()
}

fn config(upstream: &str, rest: &str) -> String {
    format!(
        r#"{{"route":{{"name":"test","upstream":"{upstream}","paths":["/v1/"],"auth_header":"Authorization","auth_format":"Bearer {{}}"}},"key":"{KEY}"{rest}}}"#
    )
}

/// A listener that answers nothing useful and keeps what it was sent.
fn listener() -> Option<(u16, Arc<Mutex<Vec<u8>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut chunk = [0u8; 4096];
            if let Ok(count) = stream.read(&mut chunk) {
                record.lock().unwrap().extend_from_slice(&chunk[..count]);
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    Some((port, seen))
}

#[test]
fn a_config_it_cannot_use_stops_it_without_repeating_the_key() {
    let good = config("http://127.0.0.1:1", "");
    for (case, text) in [
        ("empty", String::new()),
        ("cut short", good[..good.len() - 1].to_string()),
        ("unknown setting", config("http://127.0.0.1:1", r#","open":true"#)),
        ("a path in upstream", config("http://127.0.0.1:1/x", "")),
        ("no auth format", good.replace(r#","auth_format":"Bearer {}""#, "")),
        ("bad token", config("http://127.0.0.1:1", r#","token":"a\nb""#)),
        ("empty token", config("http://127.0.0.1:1", r#","token":"""#)),
        ("bad host", config("http://127.0.0.1:1", r#","hosts":["a b"]"#)),
        ("bad range", config("http://127.0.0.1:1", r#","clients":"10.0.0.0/0""#)),
    ] {
        let mut child = spawn();
        let mut stdin = child.stdin.take().unwrap();
        if !text.is_empty() {
            writeln!(stdin, "{text}").unwrap();
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{case}");
        assert!(out.stdout.is_empty(), "{case}: it said it was ready");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.starts_with("playpen gateway: "), "{case}: {stderr}");
        assert!(!stderr.contains(KEY), "{case}: {stderr}");
    }
}

#[test]
fn the_token_is_handed_out_and_replaced_only_by_the_launcher() {
    let rest = r#","token":"first","clients":"127.0.0.0/8""#;
    let Some(mut gateway) = Gateway::start(&config("http://127.0.0.1:1", rest)) else {
        return;
    };
    assert_eq!(token(), "first");
    // The agent can't set one.
    let reply = ask(8080, "POST /playpen/token HTTP/1.1\r\nContent-Length: 0");
    assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    // Lines that make no sense change nothing; they are read before the good one.
    for line in [
        "junk",
        r#"{"token":""}"#,
        r#"{"token":"a b"}"#,
        r#"{"token":"x","key":"y"}"#,
    ] {
        gateway.send(line);
    }
    gateway.send(r#"{"token":"second"}"#);
    let started = Instant::now();
    while token() == "first" && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(token(), "second");
    let log = gateway.stop();
    assert_eq!(log.matches("FAIL token update ignored").count(), 4, "{log}");
    assert!(!log.contains(KEY) && !log.contains("second"), "{log}");
}

#[test]
fn only_the_agents_network_is_answered() {
    let rest = r#","token":"first","clients":"10.255.254.0/24""#;
    let Some(gateway) = Gateway::start(&config("http://127.0.0.1:1", rest)) else {
        return;
    };
    assert_eq!(ask(8080, "GET /playpen/token HTTP/1.1"), "");
    gateway.stop();
}

#[test]
fn what_a_run_did_not_ask_for_is_off() {
    let Some(gateway) = Gateway::start(&config("http://127.0.0.1:1", "")) else {
        return;
    };
    for request in [
        "GET /playpen/token HTTP/1.1",
        "POST /playpen/task/0123456789abcdef/demo HTTP/1.1\r\nContent-Length: 0",
    ] {
        let reply = ask(8080, request);
        assert!(reply.starts_with("HTTP/1.1 403"), "{request}: {reply}");
    }
    assert!(TcpStream::connect(("127.0.0.1", 3128)).is_err(), "the proxy is on");
    gateway.stop();
}

#[test]
fn the_proxy_takes_only_the_given_hosts_and_never_a_private_address() {
    let rest = r#","hosts":["localhost","github.com"]"#;
    let Some(gateway) = Gateway::start(&config("http://127.0.0.1:1", rest)) else {
        return;
    };
    for (request, why) in [
        ("CONNECT example.com:443 HTTP/1.1", "is not allowed"),
        ("CONNECT github.com:22 HTTP/1.1", "is not allowed"),
        ("GET http://github.com/ HTTP/1.1", "is not allowed"),
        ("CONNECT gateway.playpen:8080 HTTP/1.1", "is not allowed"),
        // An allowed name that leads to a private address.
        ("CONNECT localhost:443 HTTP/1.1", "not a public address"),
    ] {
        let reply = ask(3128, request);
        assert!(
            reply.starts_with("HTTP/1.1 403") && reply.contains(why),
            "{request}: {reply}"
        );
    }
    let log = gateway.stop();
    assert_eq!(log.matches("DENY proxy").count(), 5, "{log}");
}

#[test]
fn task_panes_are_limited_in_form_and_number() {
    let Some(mut gateway) = Gateway::start(&config("http://127.0.0.1:1", r#","tasks":true"#)) else {
        return;
    };
    let post = |path: &str| ask(8080, &format!("POST {path} HTTP/1.1\r\nContent-Length: 0"));
    for bad in ["/playpen/task/0123/demo", "/playpen/tab/0123456789abcdef/$(id)"] {
        assert!(post(bad).starts_with("HTTP/1.1 400"), "{bad}");
    }
    assert!(post("/playpen/tab/0123456789abcdef/demo").starts_with("HTTP/1.1 200"));
    assert_eq!(gateway.line(), "tab 0123456789abcdef demo");
    for _ in 1..16 {
        assert!(post("/playpen/task/0123456789abcdef/demo").starts_with("HTTP/1.1 200"));
        assert_eq!(gateway.line(), "task 0123456789abcdef demo");
    }
    assert!(post("/playpen/task/0123456789abcdef/demo").starts_with("HTTP/1.1 403"));
    gateway.stop();
}

#[test]
fn the_key_is_not_sent_to_an_upstream_that_cannot_prove_itself() {
    let Some((port, seen)) = listener() else {
        assert!(std::env::var_os("CI").is_none(), "cannot open local sockets");
        eprintln!("NOT RUN: cannot open local sockets here");
        return;
    };
    // It speaks plain HTTP where TLS is expected.
    let Some(gateway) = Gateway::start(&config(&format!("https://127.0.0.1:{port}"), "")) else {
        return;
    };
    let reply = ask(8080, "GET /v1/models HTTP/1.1\r\nHost: x");
    assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
    let seen = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
    assert!(!seen.is_empty(), "the upstream was never tried");
    assert!(!seen.contains(KEY) && !reply.contains(KEY));
    let log = gateway.stop();
    assert!(log.contains("FAIL api upstream test") && !log.contains(KEY), "{log}");
}
