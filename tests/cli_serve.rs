//! `tsk serve` and `tsk join` end to end: the real binary on Home and on the device, each with a
//! home and a state directory of its own. `ssh` and `tailscale` are stand-ins. The second keeps
//! what it serves in a file with the form of `tailscale serve status --json`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tsk_tui::devices::{read_home, HomeCredentials};
use tsk_tui::domain::EnvId;
use tsk_tui::transport::{
    connect, prove, AuthError, Claim, Connection, Hello, Home, RefuseAll, Streams, AUTH_TIMEOUT,
};

use crate::machines::{appears, eventually, refused, text, World, TSK, WAIT};
use crate::pty::run_with_tty_stdin_and_piped_output;

const HOST: &str = "board.example.ts.net";

/// Home is `board`, the device `laptop`.
pub(crate) struct Homes(pub(crate) World);

/// A server that is stopped with the test.
struct Server {
    child: Child,
    lines: Receiver<String>,
}

/// Whether `signal` could be sent to `pid`.
fn kill(signal: &str, pid: &str) -> bool {
    let mut command = Command::new("/bin/kill");
    command.args([signal, pid]).stderr(Stdio::null());
    command.status().expect("kill").success()
}

impl Server {
    fn line(&self) -> String {
        self.lines.recv_timeout(WAIT).expect("a line")
    }

    fn signal(&self, signal: &str) {
        assert!(kill(signal, &self.child.id().to_string()));
    }

    fn end(mut self) -> (Option<i32>, String) {
        let status = self.child.wait().expect("end");
        let mut said = String::new();
        let mut stderr = self.child.stderr.take().expect("stderr");
        stderr.read_to_string(&mut said).expect("stderr");
        (status.code(), said)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        // In order, so that its `tailscale` goes too.
        let _ = Command::new("/bin/kill")
            .arg(self.child.id().to_string())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.wait();
    }
}

impl Homes {
    pub(crate) fn new() -> Self {
        let world = World::new();
        std::fs::create_dir_all(world.0.join("board")).expect("board");
        let script = format!(
            r#"#!/bin/sh
root='{root}'
served="$root/served.json"
echo "$*" >>"$root/tailscale-calls"
case "$*" in
"status --json --peers=false")
  printf '{{"BackendState":"Running","Self":{{"DNSName":"{HOST}."}}}}\n' ;;
"serve status --json")
  cat "$served" ;;
"serve --https="*)
  port=${{2#--https=}}
  echo $$ >"$root/tailscale-pid"
  cp "$served" "$root/before.json"
  trap 'mv "$root/before.json" "$served"; rm "$root/tailscale-pid"; exit 0' INT TERM
  funnel=
  if [ -e "$root/funnel-comes" ]; then
    echo "$3" >"$root/leads-to.new"
    mv "$root/leads-to.new" "$root/leads-to"
    while [ ! -e "$root/go-on" ]; do sleep 0.05; done
    funnel="\"AllowFunnel\":{{\"{HOST}:10000\":true}},"
  fi
  sed "s|\"Foreground\":{{}}|\"Foreground\":{{\"s1\":{{$funnel\"TCP\":{{\"$port\":{{\"HTTPS\":true}}}},\"Web\":{{\"{HOST}:$port\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"$3\"}}}}}}}}}}}}|" "$root/before.json" >"$root/next.json"
  mv "$root/next.json" "$served"
  echo "Press Ctrl+C to exit."
  while :; do sleep 0.05; done ;;
*) echo "unexpected: $*" >&2; exit 64 ;;
esac
"#,
            root = world.0.display()
        );
        crate::stub::write_stub(&world.0.join("bin").join("tailscale"), script, 0o755);
        let homes = Self(world);
        homes.set_served(&json!({}));
        homes
    }

    fn served_path(&self) -> PathBuf {
        self.0 .0.join("served.json")
    }

    /// Two routes of someone else, and what `more` adds.
    fn set_served(&self, more: &Value) {
        let mut served = json!({
            "TCP": {"443": {"HTTPS": true}, "8443": {"HTTPS": true}},
            "Web": {
                "board.example.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3773"}}},
                "board.example.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:7400"}}},
            },
            "Foreground": {},
        });
        for (key, value) in more.as_object().expect("an object") {
            served[key] = value.clone();
        }
        std::fs::write(self.served_path(), served.to_string()).expect("write");
    }

    fn served(&self) -> Value {
        let served = std::fs::read(self.served_path()).expect("read");
        serde_json::from_slice(&served).expect("json")
    }

    /// The `tailscale serve` that holds the route. `None` once it took the route back: whether its
    /// process is still listed says nothing, when nobody collects it.
    fn holder(&self) -> Option<String> {
        let pid = std::fs::read_to_string(self.0 .0.join("tailscale-pid")).ok()?;
        Some(pid.trim().to_string())
    }

    /// Someone at a terminal of Home makes a code.
    pub(crate) fn code(&self, name: &str, role: &str) -> String {
        self.code_at("board", name, role)
    }

    /// The same on the Home `machine`.
    pub(crate) fn code_at(&self, machine: &str, name: &str, role: &str) -> String {
        let args = ["serve", "pair", "--name", name, "--role", role];
        let root = self.0 .0.join(machine);
        let output = run_with_tty_stdin_and_piped_output(&root, &root, &args, 24, 80);
        let shown = text(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        let code = shown.lines().find(|line| line.starts_with("  "));
        code.unwrap_or_else(|| panic!("{shown}")).trim().to_string()
    }

    pub(crate) fn join(&self, args: &[&str], typed: &str) -> Output {
        let args = [&["join"], args].concat();
        let mut command = self.0.ready("laptop", &args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("run tsk");
        let mut stdin = child.stdin.take().expect("stdin");
        // One that refuses early does not read it.
        let _ = writeln!(stdin, "{typed}");
        drop(stdin);
        child.wait_with_output().expect("end")
    }

    pub(crate) fn paired(&self, role: &str) -> HomeCredentials {
        let code = self.code("laptop", role);
        let output = self.join(&["--ssh", "board"], &code);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        self.credentials()
    }

    pub(crate) fn credentials(&self) -> HomeCredentials {
        let kept = read_home(&self.0.state("laptop")).expect("read");
        kept.expect("paired")
    }

    /// Serve on `port` of the tailnet name, and give back the loopback port behind it.
    fn serve(&self, port: u16) -> (Server, u16) {
        let server = self.start(&["--https-port", &port.to_string()]);
        assert_eq!(server.line(), format!("serving https://{HOST}:{port}"));
        let served = self.served();
        let route = &served["Foreground"]["s1"]["Web"][format!("{HOST}:{port}")];
        let target = route["Handlers"]["/"]["Proxy"].as_str().expect("a route");
        let to = target.strip_prefix("http://127.0.0.1:").expect("loopback");
        (server, to.parse().expect("a port"))
    }

    fn start(&self, more: &[&str]) -> Server {
        let args = [&["serve", "--tailscale-serve"], more].concat();
        let mut child = self.0.start_on("board", &args);
        let (send, lines) = channel();
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        Server { child, lines }
    }
}

fn request(host: &str, more: &str) -> String {
    format!("GET /v1/link HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n{more}\r\n")
}

/// Ask for a link as the front does, and give back the status and the stream.
fn ask(port: u16, request: &str) -> (String, TcpStream) {
    try_ask(port, request).expect("an answer")
}

/// Read once from a `socket` whose read timeout is `patience`. A signal to the test process ends a read
/// early, which says nothing about the server: only then it reads again, in the time that is left.
fn read_within(
    socket: &mut TcpStream,
    byte: &mut [u8; 1],
    patience: Duration,
) -> std::io::Result<usize> {
    let until = Instant::now() + patience;
    loop {
        match socket.read(byte) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            read => return read,
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        socket.set_read_timeout(Some(left))?;
    }
}

/// [`ask`] a server that may hang up instead: closing on something unread takes the answer back.
fn try_ask(port: u16, request: &str) -> std::io::Result<(String, TcpStream)> {
    let mut socket = TcpStream::connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(WAIT))?;
    socket.write_all(request.as_bytes())?;
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") && read_within(&mut socket, &mut byte, WAIT)? == 1 {
        head.push(byte[0]);
    }
    socket.set_read_timeout(None)?;
    let head = String::from_utf8(head).expect("text");
    let status = head.split(' ').nth(1).unwrap_or_default().to_string();
    Ok((status, socket))
}

fn streams(socket: TcpStream) -> Streams {
    let (reader, closer) = (
        socket.try_clone().expect("clone"),
        socket.try_clone().expect("clone"),
    );
    Streams::new(reader, socket, move || {
        let _ = closer.shutdown(std::net::Shutdown::Both);
    })
}

/// Go in through loopback `port` with what the device keeps.
fn goes_in(port: u16, own: &HomeCredentials) -> Result<Connection, AuthError> {
    let (status, socket) = ask(port, &request(&format!("{HOST}:18443"), ""));
    assert_eq!(status, "101");
    let claim = Claim::Device {
        id: own.device_id,
        home: Home {
            id: own.home_id.clone(),
            generation: own.board_generation,
        },
    };
    let (at, token) = (format!("{HOST}:18443"), own.token.clone());
    let (streams, home, _) = prove(streams(socket), claim, token, Some(&at), AUTH_TIMEOUT)?;
    let hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
    Ok(connect(streams, &hello, Some(&home.id), RefuseAll, WAIT).expect("hello"))
}

#[test]
fn a_device_joins_over_ssh_with_a_code_from_a_terminal_at_home() {
    let homes = Homes::new();
    // Without a terminal nobody is there to carry it over.
    let args = ["serve", "pair", "--name", "laptop", "--role", "owner"];
    refused(&homes.0.tsk(&args), "needs-terminal");

    let code = homes.code("laptop", "editor");
    let flag = format!("--code={code}");
    for args in [
        &["--ssh", "board", &flag][..],
        &["--ssh", "board", &code],
        &["http://board.example.ts.net"],
    ] {
        let output = homes.join(args, &code);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let said = text(&output.stderr);
        assert!(
            said.contains("usage: tsk join") && !said.contains(&code),
            "{said}"
        );
    }
    let output = homes.join(&["--ssh", "board"], &code);
    let said = text(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let own = homes.credentials();
    assert_eq!(
        said,
        format!("joined {} as laptop (editor) over ssh board\n", own.home_id)
    );
    let asked = std::fs::read_to_string(homes.0 .0.join("ssh-words")).expect("ssh ran");
    assert!(asked.ends_with("tsk serve --stdio\n"), "{asked}");
    for (machine, name) in [("laptop", "home.json"), ("board", "devices.json")] {
        let file = homes.0.state(machine).join(name);
        let mode = |path: &std::path::Path| {
            let metadata = std::fs::metadata(path).expect("metadata");
            metadata.permissions().mode() & 0o777
        };
        assert_eq!(mode(&file), 0o600, "{name}");
        assert_eq!(mode(file.parent().expect("directory")), 0o700, "{name}");
    }

    let listed = homes.0.json(&["serve", "devices"]);
    assert_eq!(listed[0]["name"], "laptop");
    assert_eq!(
        (&listed[0]["role"], &listed[0]["runner"]),
        (&json!("editor"), &json!(false))
    );
    let registry = homes.0.state("board").join("devices.json");
    let registry = std::fs::read_to_string(registry).expect("read");
    let digest = serde_json::from_str::<Value>(&registry).expect("json")["devices"][0]["digest"]
        .as_str()
        .expect("a digest")
        .to_string();
    assert!(!registry.contains(&own.token.to_hex()), "only its digest");
    assert!(!listed.to_string().contains(&digest));

    // The same way again needs no code, and another machine cannot use the one that is spent.
    let again = homes.join(&["--ssh", "board"], "");
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    refused(
        &homes.join(&["--ssh", "board", "--replace"], &code),
        "no-pairing",
    );
    assert_eq!(homes.credentials(), own, "a failed try changes nothing");
    homes.0.ok(&["serve", "revoke", "laptop"]);
    refused(&homes.join(&["--ssh", "board"], ""), "revoked");
}

/// Whoever may log in to Home is nobody to its board, the user who owns it included.
#[test]
fn a_login_is_no_way_past_the_proof() {
    let homes = Homes::new();
    homes.paired("owner");
    let id = EnvId::parse("laptop-11111111").expect("id");
    let hello = json!({"tsk_hello": Hello::new(id, &[])});
    let load = json!({"id": 1, "method": "board-load"});
    let claim = json!({"device": {"id": homes.credentials().device_id, "home": {
        "id": homes.credentials().home_id,
        "generation": homes.credentials().board_generation,
    }}});
    let nonce = "ab".repeat(32);
    let opening = json!({"tsk_auth": 1, "claim": claim, "nonce": nonce});
    for lines in [
        vec![hello.clone(), load.clone()],
        // Its own claim, and then straight to the board without the proof.
        vec![opening.clone(), hello, load],
        vec![opening, json!({"proof": nonce})],
    ] {
        let mut command = homes.0.ready("board", &["serve", "--stdio"]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("run tsk");
        let mut stdin = child.stdin.take().expect("stdin");
        for line in &lines {
            let _ = writeln!(stdin, "{line}");
        }
        let output = child.wait_with_output().expect("end");
        drop(stdin);
        assert_eq!(output.status.code(), Some(1), "{lines:?}");
        assert!(text(&output.stderr).contains("not-let-in"));
        let said = text(&output.stdout);
        assert!(
            !said.contains("tsk_hello") && !said.contains("welcome"),
            "{said}"
        );
    }
}

#[test]
fn the_server_adds_one_route_and_takes_only_that_one_back() {
    let homes = Homes::new();
    let own = homes.paired("editor");
    let before = homes.served();
    let args = ["serve", "--tailscale-serve", "--https-port", "8443"];
    homes.0.refused(&args, "port-in-use");
    assert_eq!(homes.served(), before);

    let (server, port) = homes.serve(18443);
    let now = homes.served();
    assert_eq!((&now["TCP"], &now["Web"]), (&before["TCP"], &before["Web"]));
    let host = format!("{HOST}:18443");
    for (request, status) in [
        (request(&host, "Tailscale-Funnel-Request: ?1\r\n"), "403"),
        (
            request(&host, "Origin: https://board.example.ts.net\r\n"),
            "403",
        ),
        (request(HOST, ""), "421"),
        (request("127.0.0.1", ""), "421"),
        (
            request(&host, &format!("Pad: {}\r\n", "a".repeat(9000))),
            "431",
        ),
        // Who tailscale says it is counts for nothing.
        (
            request(&host, "Tailscale-User-Login: owner@example.com\r\n"),
            "101",
        ),
    ] {
        let (answered, mut socket) = ask(port, &request);
        assert_eq!(answered, status);
        if status == "101" {
            socket
                .write_all(b"{\"id\":1,\"method\":\"ping\"}\n")
                .expect("send");
            let mut told = String::new();
            socket.read_to_string(&mut told).expect("the end");
            assert_eq!(told, "", "nothing without a proof");
        }
    }

    let link = goes_in(port, &own).expect("in");
    assert_eq!(server.line(), "connected laptop");
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
    server.signal("-INT");
    assert!(link.ended_within(WAIT).is_some());
    assert_eq!(server.line(), "disconnected laptop");
    let (code, said) = server.end();
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(homes.served(), before);
    let calls = std::fs::read_to_string(homes.0 .0.join("tailscale-calls")).expect("calls");
    for call in calls.lines() {
        let known = call.starts_with("status --json")
            || call == "serve status --json"
            || call.starts_with("serve --https=18443 http://127.0.0.1:");
        assert!(known, "{call}");
    }

    // Someone else gets the port, and hears nothing but who would like to come in.
    let rogue = TcpListener::bind(("127.0.0.1", port)).expect("the port is free again");
    let heard = std::thread::spawn(move || {
        let (mut socket, _) = rogue.accept().expect("caller");
        let mut reader = BufReader::new(socket.try_clone().expect("clone"));
        let mut heard = String::new();
        while !heard.ends_with("\r\n\r\n") {
            reader.read_line(&mut heard).expect("request");
        }
        socket
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
            .expect("answer");
        reader.read_line(&mut heard).expect("claim");
        let made_up = json!({"proven": {"nonce": "cd".repeat(32), "proof": "ef".repeat(32)}});
        writeln!(socket, "{made_up}").expect("answer");
        reader.read_to_string(&mut heard).expect("the rest");
        heard
    });
    assert_eq!(goes_in(port, &own).err(), Some(AuthError::HomeNotProven));
    let heard = heard.join().expect("rogue");
    assert!(
        heard.contains("tsk_auth") && !heard.contains("proof"),
        "{heard}"
    );
    assert!(!heard.contains(&own.token.to_hex()));
}

#[test]
fn a_revoke_in_another_process_ends_the_open_link() {
    let homes = Homes::new();
    let own = homes.paired("worker");
    let (server, port) = homes.serve(18443);
    let link = goes_in(port, &own).expect("in");
    assert_eq!(server.line(), "connected laptop");
    assert_eq!(link.ended_within(Duration::from_millis(600)), None);
    assert_eq!(
        homes.0.ok(&["serve", "revoke", "laptop"]),
        "revoked laptop\n"
    );
    assert!(link.ended_within(WAIT).is_some());
    assert_eq!(server.line(), "disconnected laptop");
    match goes_in(port, &own).err() {
        Some(AuthError::Refused(error)) => assert_eq!(error.code, "revoked"),
        other => panic!("{other:?}"),
    }
    let listed = homes.0.json(&["serve", "devices"]);
    assert!(listed[0]["revoked"].is_u64(), "{listed}");
}

/// What a caller is told before it said anything. One that did speak may lose the answer: closing
/// on something unread takes it back.
fn told_at_once(port: u16) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    socket.set_read_timeout(Some(WAIT)).expect("timeout");
    let mut told = [0; 12];
    socket.read_exact(&mut told).expect("an answer");
    text(&told)
}

/// The link is made, but nobody has proven anything: such callers have 32 places in all, and
/// give them back within the time the proof may take.
#[test]
fn callers_that_only_got_a_link_have_few_places() {
    let homes = Homes::new();
    let own = homes.paired("editor");
    let (server, port) = homes.serve(18443);
    // One that proved who it is takes none of them.
    let link = goes_in(port, &own).expect("in");
    assert_eq!(server.line(), "connected laptop");
    let hello = request(&format!("{HOST}:18443"), "");
    let mut silent: Vec<TcpStream> = (0..32)
        .map(|_| {
            let (status, socket) = ask(port, &hello);
            assert_eq!(status, "101");
            socket
        })
        .collect();
    assert_eq!(told_at_once(port), "HTTP/1.1 503");
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
    // Hung up on, without a word from them.
    let first = &mut silent[0];
    first.set_read_timeout(Some(WAIT)).expect("timeout");
    let end = read_within(first, &mut [0], WAIT);
    assert_eq!(end.expect("the end"), 0);
    let answer = || try_ask(port, &hello).map(|(status, _)| status);
    eventually("a place is free", || {
        answer().is_ok_and(|told| told == "101")
    });
    drop(link);
    goes_in(port, &own).expect("in again");
}

#[test]
fn nothing_is_served_while_funnel_is_on() {
    let homes = Homes::new();
    // Raw TCP: what comes that way has no header that tells.
    homes.set_served(&json!({"AllowFunnel": {"board.example.ts.net:10000": true}}));
    let args = ["serve", "--tailscale-serve"];
    homes.0.refused(&args, "funnel-on");
    let running = json!({"s9": {"AllowFunnel": {"board.example.ts.net:443": true}}});
    homes.set_served(&json!({ "Foreground": running }));
    homes.0.refused(&args, "funnel-on");
    let calls = std::fs::read_to_string(homes.0 .0.join("tailscale-calls")).expect("calls");
    assert!(!calls.contains("--https="), "{calls}");
}

/// Funnel comes on while the route is made. Whoever came by then was never let in.
#[test]
fn nobody_is_answered_before_the_route_is_known_to_be_private() {
    let homes = Homes::new();
    let before = homes.served();
    let root = &homes.0 .0;
    std::fs::write(root.join("funnel-comes"), "").expect("write");
    let server = homes.start(&[]);
    appears(&root.join("leads-to"));
    let target = std::fs::read_to_string(root.join("leads-to")).expect("read");
    let port = target.trim().rsplit(':').next().expect("a port");
    let port: u16 = port.parse().expect("a port");
    let mut early = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let hello = request(&format!("{HOST}:18443"), "");
    early.write_all(hello.as_bytes()).expect("send");
    let patience = Duration::from_millis(500);
    early.set_read_timeout(Some(patience)).expect("timeout");
    let heard = read_within(&mut early, &mut [0], patience).map_err(|error| error.kind());
    let waits = [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::TimedOut];
    assert!(heard.is_err_and(|kind| waits.contains(&kind)), "{heard:?}");
    std::fs::write(root.join("go-on"), "").expect("write");
    assert!(server.lines.recv_timeout(WAIT).is_err(), "it never served");
    let (code, said) = server.end();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("funnel-on"), "{said}");
    let mut told = Vec::new();
    let _ = early.read_to_end(&mut told);
    assert_eq!(text(&told), "");
    assert_eq!(homes.served(), before);
}

/// Funnel comes on while a device is there. The server looks every 15 seconds.
#[test]
fn a_running_server_ends_when_funnel_comes_on() {
    let homes = Homes::new();
    let own = homes.paired("editor");
    let (server, port) = homes.serve(18443);
    let link = goes_in(port, &own).expect("in");
    let mut served = homes.served();
    served["AllowFunnel"] = json!({"board.example.ts.net:10000": true});
    std::fs::write(homes.served_path(), served.to_string()).expect("write");
    assert!(link.ended_within(WAIT).is_some());
    let (code, said) = server.end();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("funnel-on"), "{said}");
}

#[test]
fn a_server_ends_with_its_route_and_with_nothing_left_behind() {
    let homes = Homes::new();
    let (server, port) = homes.serve(18443);
    // As when tailscaled restarts.
    assert!(kill("-TERM", &homes.holder().expect("it runs")));
    let (code, said) = server.end();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("tailscale serve ended"), "{said}");
    eventually("the port is free", || {
        TcpStream::connect(("127.0.0.1", port)).is_err()
    });
}

/// Nothing of the server runs after that, so something else has to take the route back. Until then
/// it would lead to whoever gets the loopback port next.
#[test]
fn a_server_that_is_killed_leaves_no_route() {
    let homes = Homes::new();
    let before = homes.served();
    let (server, _) = homes.serve(18443);
    assert!(homes.holder().is_some());
    assert_ne!(homes.served(), before);
    server.signal("-KILL");
    let (code, _) = server.end();
    assert_eq!(code, None);
    eventually("its tailscale ended", || homes.holder().is_none());
    assert_eq!(homes.served(), before);
}

/// A route is only asked for once there is something of tsk that it leads to.
#[test]
fn a_loopback_port_in_use_is_left_to_whoever_has_it() {
    let homes = Homes::new();
    let before = homes.served();
    let other = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = other.local_addr().expect("address").port().to_string();
    let server = homes.start(&["--port", &port]);
    assert!(server.lines.recv_timeout(WAIT).is_err(), "it never served");
    let (code, said) = server.end();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains(": port-in-use: "), "{said}");
    assert_eq!(homes.served(), before);
    let calls = std::fs::read_to_string(homes.0 .0.join("tailscale-calls")).expect("calls");
    assert!(!calls.contains("--https="), "{calls}");
}

/// The tsk that a login finds is not always the one to ask, and the way there is kept.
#[test]
fn a_device_joins_over_ssh_with_a_tsk_of_its_own_path() {
    let homes = Homes::new();
    let bin = homes.0 .0.join("board").join("home").join("own bin");
    std::fs::create_dir_all(&bin).expect("bin");
    std::os::unix::fs::symlink(TSK, bin.join("tsk-next")).expect("tsk there");
    let path = bin.join("tsk-next").display().to_string();
    // Nothing else there would do.
    std::fs::remove_file(homes.0 .0.join("remote-bin").join("tsk")).expect("remove");
    let code = homes.code("laptop", "editor");
    let output = homes.join(&["--ssh", "board", "--tsk", &path], &code);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let asked = std::fs::read_to_string(homes.0 .0.join("ssh-words")).expect("ssh ran");
    assert!(
        asked.ends_with(&format!("'{path}' serve --stdio\n")),
        "{asked}"
    );
    let ssh = homes.credentials().ssh.expect("the way there");
    assert_eq!((ssh.destination, ssh.tsk), ("board".into(), Some(path)));
}

/// What ssh says is the only hint there is.
#[test]
fn a_machine_that_ssh_cannot_reach_says_why() {
    let homes = Homes::new();
    let code = homes.code("laptop", "editor");
    let output = homes.join(&["--ssh", "nowhere"], &code);
    refused(&output, "unreachable");
    let said = text(&output.stderr);
    assert!(
        said.contains("Could not resolve hostname nowhere"),
        "{said}"
    );
    assert!(!homes.0.state("laptop").join("home.json").exists());
}

/// Its tasks are at its Home, so it has no board to serve, and must not come to have one.
#[test]
fn a_machine_that_joined_a_board_is_no_home() {
    let homes = Homes::new();
    homes.paired("owner");
    for args in [
        &["serve", "--stdio"][..],
        &["serve", "--tailscale-serve"],
        &["serve", "devices"],
        &["serve", "revoke", "laptop"],
        &["serve", "pair", "--name", "a", "--role", "owner"],
    ] {
        let output = homes.0.ready("laptop", args).output().expect("run tsk");
        refused(&output, "not-the-home");
    }
    assert!(!homes.0.state("laptop").join("tsk.json").exists());
}
