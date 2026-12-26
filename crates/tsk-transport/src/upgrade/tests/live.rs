//! The link through a real `tailscale serve`, which the loopback tests only stand in for.

use super::*;

/// How long the link says nothing: longer than any idle limit a proxy is likely to have.
const IDLE: Duration = Duration::from_secs(35);

/// Needs a port that `tailscale serve` passes on to loopback. This gives it one that nothing else
/// uses, takes back only that one however the test ends, and says whether all is as before:
///
/// ```sh
/// port=18443 to=18444
/// before=$(tailscale serve status --json) || exit 1
/// case $before in *"\"$port\""*) echo "port $port is already served" >&2; exit 1 ;; esac
/// restore() {
///   tailscale serve --https=$port off
///   [ "$(tailscale serve status --json)" = "$before" ] && echo "serve status: as before" && return
///   echo "serve status: CHANGED" >&2; exit 1
/// }
/// trap restore EXIT
/// trap 'exit 1' HUP INT TERM
/// tailscale serve --bg --https=$port http://127.0.0.1:$to || exit 1
/// name=$(tailscale status --json | jq -r '.Self.DNSName | rtrimstr(".")')
/// TSK_LIVE_LINK_URL=https://$name:$port TSK_LIVE_LINK_PORT=$to \
///   cargo test -p tsk-transport live_serve -- --ignored --nocapture
/// ```
#[test]
#[ignore = "needs a tailscale serve route"]
fn live_serve_carries_the_link_both_ways_and_again_after_it_ended() {
    let set = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let url = LinkUrl::parse(&set("TSK_LIVE_LINK_URL")).expect("url");
    let port = set("TSK_LIVE_LINK_PORT").parse().expect("port");
    let host = url.to_string().split_off("https://".len());
    let board = Board::serve(Listener::bind(port, [host]).expect("bind"));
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
    client.keep_alive().expect("heartbeat");
    let kept_since = Instant::now();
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
