//! What `tsk serve` asks of `tailscale`, by its command line: the name of this machine, what it
//! serves already, and one more route for as long as the server runs.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::HomeError;
use crate::process::{self, Leash};

const TAILSCALE: &str = "tailscale";

/// For one question.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// For a new route to show up in what is served. The first one of a machine may have to wait for
/// the tailnet's word on it.
const ROUTE_TIMEOUT: Duration = Duration::from_secs(20);
const ROUTE_CHECK: Duration = Duration::from_millis(100);

/// For the command that holds the route to take it back.
#[cfg(unix)]
const END_GRACE: Duration = Duration::from_secs(3);

/// How many of the last lines of that command are kept.
const LINES_KEPT: usize = 20;

pub(super) const FUNNEL_ON: &str = "funnel-on";

fn ask(arguments: &[&str]) -> Result<Value, HomeError> {
    let failed = |reason: String| HomeError::refused("tailscale-failed", reason);
    let mut command = Command::new(TAILSCALE);
    command.args(arguments).stdin(Stdio::null());
    let output = process::output(&mut command, TAILSCALE, ANSWER_TIMEOUT).map_err(failed)?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let line = last_line(said.lines()).unwrap_or("no reason given");
        return Err(failed(format!("tailscale {}: {line}", arguments.join(" "))));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| failed(format!("tailscale {} is no JSON", arguments.join(" "))))
}

fn last_line<'a>(lines: impl DoubleEndedIterator<Item = &'a str>) -> Option<&'a str> {
    lines.rev().map(str::trim).find(|line| !line.is_empty())
}

/// This machine's name on its tailnet, which its certificate is for.
pub(super) fn own_name() -> Result<String, HomeError> {
    let status = ask(&["status", "--json", "--peers=false"])?;
    let name = status["Self"]["DNSName"].as_str().unwrap_or_default();
    let name = name.trim_end_matches('.');
    if status["BackendState"] != "Running" || name.is_empty() {
        return Err(HomeError::refused(
            "tailscale-failed",
            "this machine is not connected to a tailnet; tailscale status says more",
        ));
    }
    Ok(name.to_string())
}

/// Everything this machine serves, as `tailscale serve` has it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Served(Value);

impl Served {
    pub(super) fn now() -> Result<Self, HomeError> {
        Self::read(ask(&["serve", "status", "--json"])?).ok_or_else(|| {
            HomeError::refused(
                "tailscale-failed",
                "tailscale serve status is not what tsk knows",
            )
        })
    }

    /// Nothing at all is `null` or `{}`.
    fn read(config: Value) -> Option<Self> {
        (config.is_object() || config.is_null()).then_some(Self(config))
    }

    /// The configuration that stays, and one for each `tailscale serve` that runs.
    fn configs(&self) -> impl Iterator<Item = &Value> {
        let running = self.0["Foreground"].as_object();
        std::iter::once(&self.0).chain(running.into_iter().flat_map(|all| all.values()))
    }

    /// Whether anything of this machine is open to the internet through Tailscale Funnel, HTTP or
    /// raw TCP. The latter puts no header on what it passes on, so only this tells.
    fn funnel_is_on(&self) -> bool {
        self.configs().any(|config| match &config["AllowFunnel"] {
            Value::Null => false,
            Value::Object(ports) => ports.values().any(|on| on != &Value::Bool(false)),
            // Not a form that is known, so not one that is known to be off.
            _ => true,
        })
    }

    /// Refuses while some of it is open to the internet.
    pub(super) fn check_funnel(&self) -> Result<(), HomeError> {
        match self.funnel_is_on() {
            false => Ok(()),
            true => Err(HomeError::refused(
                FUNNEL_ON,
                "Tailscale Funnel is on, so this machine is open to the internet; tsk serve runs only without it (tailscale funnel status)",
            )),
        }
    }

    /// Whether `port` of this machine's name leads anywhere yet.
    pub(super) fn has(&self, port: u16) -> bool {
        let port = port.to_string();
        let is_port = |key: &String| key.rsplit(':').next() == Some(port.as_str());
        let has = |ports: &Value| ports.as_object().is_some_and(|all| all.keys().any(is_port));
        self.configs()
            .any(|config| has(&config["TCP"]) || has(&config["Web"]))
    }

    /// Whether `https://<name>:<port>` leads to `target`.
    fn leads(&self, name: &str, port: u16, target: &str) -> bool {
        let at = format!("{name}:{port}");
        self.configs()
            .any(|config| config["Web"][&at]["Handlers"]["/"]["Proxy"] == target)
    }
}

/// `https://<name>:<port>` leading to a loopback port, for as long as this is kept.
///
/// It belongs to a `tailscale serve` that runs in the foreground. tailscaled keeps such a route
/// apart from the others and forgets it when that command ends, however it does, so nothing that
/// was served before is ever written. A leash ends the command when this process is killed.
pub(super) struct Route {
    holder: Child,
    /// After the command in [`Drop`], too: until then it may still be needed.
    leash: Option<Leash>,
    said: Arc<Mutex<Vec<String>>>,
}

impl Route {
    /// To be called on the thread that then keeps the route ([`Leash::prepare`]).
    ///
    /// `port` must be free. Give up early once `stop` says so, and at once when Funnel comes on.
    pub(super) fn open(
        name: &str,
        port: u16,
        to: u16,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, HomeError> {
        let target = format!("http://127.0.0.1:{to}");
        let mut command = Command::new(TAILSCALE);
        command
            .args(["serve", &format!("--https={port}"), &target])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Ctrl+C at the terminal is for tsk, which takes the route back itself.
        #[cfg(unix)]
        Leash::prepare(&mut command);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(
            &mut command,
            windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP,
        );
        let failed = |reason: String| HomeError::refused("tailscale-failed", reason);
        let mut holder = command
            .spawn()
            .map_err(|error| failed(format!("could not run tailscale: {error}")))?;
        let said = Arc::default();
        keep_lines(holder.stdout.take(), &said);
        keep_lines(holder.stderr.take(), &said);
        let mut route = Self {
            holder,
            leash: None,
            said,
        };
        let leash = Leash::on(&route.holder);
        route.leash = Some(leash.map_err(|error| {
            failed(format!(
                "could not tie tailscale serve to this process: {error}"
            ))
        })?);
        let asked = Instant::now();
        loop {
            if stop() {
                return Ok(None);
            }
            if let Some(reason) = route.ended() {
                return Err(failed(reason));
            }
            let served = Served::now()?;
            served.check_funnel()?;
            if served.leads(name, port, &target) {
                return Ok(Some(route));
            }
            if asked.elapsed() > ROUTE_TIMEOUT {
                let line = route.last_words();
                return Err(failed(format!("tailscale serve did not start: {line}")));
            }
            thread::sleep(ROUTE_CHECK);
        }
    }

    /// Why the route is gone, once it is.
    pub(super) fn ended(&mut self) -> Option<String> {
        match self.holder.try_wait() {
            Ok(None) => None,
            Ok(Some(_)) => Some(format!("tailscale serve ended: {}", self.last_words())),
            Err(error) => Some(format!("tailscale serve is lost: {error}")),
        }
    }

    fn last_words(&self) -> String {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let line = last_line(said.iter().map(String::as_str));
        line.unwrap_or("it gave no reason").to_string()
    }

    #[cfg(unix)]
    fn signal(&self, signal: libc::c_int) {
        // Its whole group: `tailscale` may be a script around the real one.
        if let Ok(group) = libc::pid_t::try_from(self.holder.id()) {
            // SAFETY: takes no pointers. The child is not reaped yet, so its number is its own.
            unsafe { libc::kill(-group, signal) };
        }
    }
}

impl Drop for Route {
    /// The leash goes last, as the fields do after this.
    fn drop(&mut self) {
        if !matches!(self.holder.try_wait(), Ok(None)) {
            return;
        }
        #[cfg(unix)]
        {
            self.signal(libc::SIGINT);
            let asked = Instant::now();
            while asked.elapsed() < END_GRACE {
                if !matches!(self.holder.try_wait(), Ok(None)) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            self.signal(libc::SIGKILL);
        }
        let _ = self.holder.kill();
        let _ = self.holder.wait();
    }
}

/// Read `from` to its end, so that its writer never blocks, and keep the last lines.
fn keep_lines(from: Option<impl Read + Send + 'static>, kept: &Arc<Mutex<Vec<String>>>) {
    let kept = Arc::clone(kept);
    let Some(from) = from else { return };
    thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
            kept.push(line);
            let excess = kept.len().saturating_sub(LINES_KEPT);
            kept.drain(..excess);
        }
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn served(config: Value) -> Served {
        Served::read(config).expect("a config")
    }

    /// The forms are those of `ipn.ServeConfig` in tailscale's `ipn/serve.go`.
    #[test]
    fn funnel_is_seen_wherever_it_is_on() {
        let web = json!({"host.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:1"}}}});
        for on in [
            json!({"AllowFunnel": {"host.ts.net:443": true}, "Web": web}),
            // `tailscale funnel --tcp 8443 tcp://localhost:7000`
            json!({
                "TCP": {"8443": {"TCPForward": "localhost:7000"}},
                "AllowFunnel": {"host.ts.net:8443": true},
            }),
            // Without `--bg`.
            json!({"Foreground": {"session": {"AllowFunnel": {"host.ts.net:443": true}}}}),
            json!({"AllowFunnel": {"host.ts.net:80": false, "host.ts.net:443": true}}),
            json!({"AllowFunnel": ["a form of a later version"]}),
        ] {
            assert!(served(on.clone()).funnel_is_on(), "{on}");
        }
        for off in [
            Value::Null,
            json!({}),
            json!({"TCP": {"443": {"HTTPS": true}}, "Web": web}),
            json!({"AllowFunnel": {}}),
            json!({"AllowFunnel": {"host.ts.net:443": false}}),
            json!({"Foreground": {"session": {"Web": web}}}),
        ] {
            assert!(!served(off.clone()).funnel_is_on(), "{off}");
        }
        for unknown in [json!([]), json!("none"), json!(7)] {
            assert_eq!(Served::read(unknown), None);
        }
    }

    #[test]
    fn a_port_is_taken_by_any_kind_of_route() {
        let config = served(json!({
            "TCP": {"443": {"HTTPS": true}, "5432": {"TCPForward": "localhost:5432"}},
            "Web": {"host.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3000"}}}},
            "Foreground": {"session": {
                "TCP": {"9443": {"HTTPS": true}},
                "Web": {"host.ts.net:9443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:7"}}}},
            }},
        }));
        for port in [443, 5432, 9443] {
            assert!(config.has(port), "{port}");
        }
        for port in [43, 3000, 18443] {
            assert!(!config.has(port), "{port}");
        }
        assert!(config.leads("host.ts.net", 9443, "http://127.0.0.1:7"));
        assert!(!config.leads("host.ts.net", 9443, "http://127.0.0.1:70"));
        assert!(!config.leads("host.ts.net", 443, "http://127.0.0.1:7"));
    }
}
