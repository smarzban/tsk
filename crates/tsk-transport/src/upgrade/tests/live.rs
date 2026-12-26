//! The link through a real `tailscale serve`, which the loopback tests only stand in for.

use super::*;

/// How long the link says nothing: longer than any idle limit a proxy is likely to have.
const IDLE: Duration = Duration::from_secs(35);

/// `TSK_LIVE_LINK_URL` is the served address, and `TSK_LIVE_LINK_PORT` the loopback port that
/// it passes on to:
///
/// ```sh
/// tailscale serve --bg --https=18443 http://127.0.0.1:$TSK_LIVE_LINK_PORT
/// cargo test -p tsk-transport live_serve -- --ignored --nocapture
/// tailscale serve --https=18443 off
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
    let past_one = HEARTBEAT + Duration::from_secs(3);
    assert_eq!(client.ended_within(past_one), None);
    said("dialled again: open past a 15 s heartbeat");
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
