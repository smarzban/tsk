//! The link through a real `tailscale serve`, which the loopback tests only stand in for.

use std::process::{Child, Command, Stdio};

use super::*;

/// How long the link says nothing: longer than any idle limit a proxy is likely to have.
const IDLE: Duration = Duration::from_secs(35);

/// Which port of this machine's tailnet name to serve on for as long as the test runs.
const PORT: &str = "TSK_LIVE_LINK_HTTPS_PORT";

fn tailscale(arguments: &[&str]) -> String {
    let mut command = Command::new("tailscale");
    let output = command.args(arguments).stdin(Stdio::null()).output();
    let output = output.expect("run tailscale");
    let refused = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments:?}: {refused}");
    String::from_utf8(output.stdout).expect("text")
}

fn serve_status() -> String {
    tailscale(&["serve", "status", "--json"])
}

/// Whether a serve status has `port` anywhere: as a key `8443`, or `name:8443`.
fn serves(status: &Value, port: u16) -> bool {
    let is_port = |key: &str| key.rsplit(':').next() == Some(port.to_string().as_str());
    match status {
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| is_port(key) || serves(value, port)),
        Value::Array(values) => values.iter().any(|value| serves(value, port)),
        _ => false,
    }
}

/// A port served to the tailnet, until this is dropped.
struct Route {
    /// Takes the route back once its stdin closes, so also when this process is interrupted or
    /// killed, which drops nothing.
    undo: Child,
    before: String,
}

impl Route {
    /// Serve `port`, which nothing may use yet, from loopback port `to`, which must be bound:
    /// whatever listens there is open to the tailnet.
    fn open(port: u16, to: u16) -> Self {
        let before = serve_status();
        let status = serde_json::from_str(&before).expect("a serve status");
        assert!(!serves(&status, port), "port {port} is served already");
        let https = format!("--https={port}");
        let undo = Command::new("sh")
            .args(["-c", UNDO, "sh", &https])
            .stdin(Stdio::piped())
            .spawn()
            .expect("run sh");
        let route = Self { undo, before };
        tailscale(&["serve", "--bg", &https, &format!("http://127.0.0.1:{to}")]);
        route
    }
}

/// Outlives the signals that end the test. `cat` returns when the test is gone.
const UNDO: &str = "trap '' HUP INT TERM; cat; exec tailscale serve \"$1\" off";

impl Drop for Route {
    fn drop(&mut self) {
        drop(self.undo.stdin.take());
        let undone = self.undo.wait();
        // A panic during a panic would hide the first.
        if thread::panicking() {
            println!("tailscale serve off: {undone:?}. Check `tailscale serve status`");
            return;
        }
        assert!(undone.expect("wait").success(), "the route is still there");
        assert_eq!(serve_status(), self.before, "the serve status changed");
        println!("serve status: as before");
    }
}

#[test]
fn a_port_is_seen_wherever_a_serve_status_has_it() {
    let status = json!({
        "TCP": {"443": {"HTTPS": true}},
        "Web": {"board.example.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3000"}}}},
        "Foreground": {"session": {"TCP": {"9443": {"HTTPS": true}}}},
    });
    for port in [443, 8443, 9443] {
        assert!(serves(&status, port), "{port}");
    }
    for port in [3000, 43, 18443] {
        assert!(!serves(&status, port), "{port}");
    }
    assert!(!serves(&json!({}), 443));
}

/// Serves a port that nothing else uses, and takes it back however the test ends:
///
/// ```sh
/// TSK_LIVE_LINK_HTTPS_PORT=18443 cargo test -p tsk-transport live_serve -- --ignored --nocapture
/// ```
#[test]
#[ignore = "changes this machine's tailscale serve while it runs"]
fn live_serve_carries_the_link_both_ways_and_again_after_it_ended() {
    let port = std::env::var(PORT).unwrap_or_else(|_| panic!("{PORT} is not set"));
    let port = port.parse().expect("a port");
    let status = tailscale(&["status", "--json"]);
    let status: Value = serde_json::from_str(&status).expect("a status");
    let name = status["Self"]["DNSName"].as_str().expect("a name");
    let host = format!("{}:{port}", name.trim_end_matches('.'));
    let url = LinkUrl::parse(&format!("https://{host}")).expect("url");
    // First, so that the route never leads to a port that something else may take.
    let listener = Listener::bind(0, [host]).expect("bind");
    let to = listener.local_addr().expect("address").port();
    let board = Board::serve(listener);
    let _route = Route::open(port, to);
    let tls = Tls::new().expect("tls");
    let started = Instant::now();
    let said = |what: &str| println!("{:>6.2}s {what}", started.elapsed().as_secs_f32());

    // The two waits run side by side, each on a link of its own.
    let (idle, idle_there) = talk(dial(&url, &tls, WAIT).expect("dial"), &board);
    said("idle link: requests and notifications both ways");
    let (client, server) = talk(dial(&url, &tls, WAIT).expect("dial"), &board);
    let silent_since = Instant::now();
    let long = json!("x".repeat(8 * 1024 * 1024));
    assert_eq!(client.call("echo", long.clone(), WAIT), Ok(long));
    said("first link: 8 MiB there and back");
    drop(server);
    let ended = client.ended_within(WAIT).expect("the end is noticed");
    said(&format!(
        "first link: the server ended it, the client heard: {ended}"
    ));

    let (client, server) = talk(dial(&url, &tls, WAIT).expect("dial again"), &board);
    said("dialled again: requests and notifications both ways");
    let kept_since = Instant::now();
    client.keep_alive().expect("heartbeat");
    let asked = board.notified.recv_timeout(HEARTBEAT * 2);
    assert_eq!(asked, Ok(("ping".to_string(), Value::Null)));
    assert!(kept_since.elapsed() >= HEARTBEAT);
    said("dialled again: the server was asked for a sign of life after 15 s");
    assert_eq!(client.ended_within(Duration::from_secs(3)), None);
    said("dialled again: still open");
    drop(client);
    let ended = server.ended_within(WAIT).expect("the end is noticed");
    said(&format!(
        "dialled again: the client ended it, the server heard: {ended}"
    ));

    let rest = IDLE.saturating_sub(silent_since.elapsed());
    assert_eq!(idle.ended_within(rest), None);
    let still = idle_there.call("echo", json!("still"), WAIT);
    assert_eq!(still, Ok(json!("still")));
    said("idle link: still open after 35 s of silence, without a heartbeat");
}
