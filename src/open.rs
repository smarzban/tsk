//! Open an artifact's target with the system's own opener, never through a shell.
//!
//! The target is one argument of the opener's argv, checked again right before it is used. The
//! opener runs detached: no terminal, no wait, so it can neither paint over the board nor hold
//! it up.

use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::domain::{is_http_url, validate_target, Artifact, EnvId};

/// Which opener a system has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
    /// Linux and every other Unix: `xdg-open`, which needs a display.
    OtherUnix,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::OtherUnix
        }
    }
}

/// How the board opens a target. Tests pass a closure, so none ever starts a browser.
#[derive(Clone)]
pub struct Opener(Arc<OpenFn>);

type OpenFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

impl fmt::Debug for Opener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Opener")
    }
}

impl Opener {
    pub fn new(open: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(open))
    }

    /// This system's opener.
    pub fn system() -> Self {
        Self::new(|target| {
            open_with(
                Platform::current(),
                |name| std::env::var_os(name).is_some_and(|value| !value.is_empty()),
                |path| path.exists(),
                target,
                spawn_detached,
            )
        })
    }

    /// Open `artifact`, or say in one line why it did not open. A file on another environment
    /// than `here` refuses before the opener is asked: this disk may hold a different file at
    /// that path. A URL opens anywhere.
    pub fn open(&self, artifact: &Artifact, here: Option<&EnvId>) -> Result<(), String> {
        let target = &artifact.target;
        match &artifact.env {
            Some(env) if !is_http_url(target) && here != Some(env) => Err(format!(
                "could not open {target}: the file is on environment {env}"
            )),
            _ => (self.0)(target),
        }
    }
}

/// Build the opener's argv for `target` and hand it to `spawn`. `env_set` says whether an
/// environment variable has a value, and `path_exists` whether a local file is there: the
/// opener runs detached, so nothing would report a missing one afterwards.
pub fn open_with(
    platform: Platform,
    env_set: impl Fn(&str) -> bool,
    path_exists: impl Fn(&Path) -> bool,
    target: &str,
    spawn: impl FnOnce(&str, &[&str]) -> io::Result<()>,
) -> Result<(), String> {
    // A hand-edited store can hold anything; only a URL or an absolute path reaches an opener,
    // so a target is never read as one of its options.
    let target =
        validate_target(target).map_err(|error| format!("could not open {target}: {error}"))?;
    let target = target.as_str();
    if !is_http_url(target) && !path_exists(Path::new(target)) {
        return Err(format!("could not open {target}: file does not exist"));
    }
    let (program, args): (&str, Vec<&str>) = match platform {
        Platform::Mac => ("open", vec![target]),
        Platform::Windows => ("rundll32", vec!["url.dll,FileProtocolHandler", target]),
        Platform::OtherUnix => {
            if !env_set("DISPLAY") && !env_set("WAYLAND_DISPLAY") {
                return Err(format!("no display to open {target} on"));
            }
            ("xdg-open", vec![target])
        }
    };
    spawn(program, &args)
        .map_err(|error| format!("could not open {target}: {program} did not start ({error})"))
}

/// Start `program` with no stdio, in its own process group, with no console window. A thread
/// reaps it so a long-lived board leaves no zombies.
fn spawn_detached(program: &str, args: &[&str]) -> io::Result<()> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const URL: &str = "https://example.com/pull/42?a=1&b=$(id);x";

    fn argv(
        platform: Platform,
        display: Option<&str>,
        target: &str,
    ) -> Result<Vec<String>, String> {
        let seen = RefCell::new(Vec::new());
        open_with(
            platform,
            |name| display == Some(name),
            |path| panic!("probed {path:?}"),
            target,
            |program, args| {
                seen.borrow_mut().push(program.to_string());
                seen.borrow_mut()
                    .extend(args.iter().map(|arg| arg.to_string()));
                Ok(())
            },
        )?;
        Ok(seen.into_inner())
    }

    #[test]
    fn each_platform_passes_the_target_as_one_argument_and_no_shell() {
        assert_eq!(argv(Platform::Mac, None, URL).unwrap(), ["open", URL]);
        assert_eq!(
            argv(Platform::Windows, None, URL).unwrap(),
            ["rundll32", "url.dll,FileProtocolHandler", URL]
        );
        for display in ["DISPLAY", "WAYLAND_DISPLAY"] {
            assert_eq!(
                argv(Platform::OtherUnix, Some(display), URL).unwrap(),
                ["xdg-open", URL]
            );
        }
    }

    #[test]
    fn without_a_display_nothing_starts() {
        assert_eq!(
            argv(Platform::OtherUnix, None, URL).unwrap_err(),
            format!("no display to open {URL} on")
        );
    }

    #[test]
    fn a_target_that_is_not_a_url_or_absolute_path_never_reaches_the_opener() {
        for target in [
            "-a Calculator",
            "notes.md",
            "file:///etc/hosts",
            r"\\server\share\a.txt",
            "//server/share/a.txt",
            "",
        ] {
            let refusal = open_with(
                Platform::Mac,
                |_| true,
                |_| true,
                target,
                |_, _| panic!("{target:?} was opened"),
            )
            .unwrap_err();
            assert!(refusal.starts_with("could not open"), "{refusal}");
        }
    }

    #[test]
    fn a_missing_file_is_refused_before_anything_starts_and_a_url_is_never_probed() {
        let file = if cfg!(windows) {
            r"C:\tmp\my shot.png"
        } else {
            "/tmp/my shot.png"
        };
        let started = std::cell::Cell::new(0);
        let open = |target: &str, exists: bool| {
            open_with(
                Platform::Mac,
                |_| true,
                |path| {
                    assert_eq!(path, Path::new(file), "only a local file is looked up");
                    exists
                },
                target,
                |_, args| {
                    assert_eq!(args, [target]);
                    started.set(started.get() + 1);
                    Ok(())
                },
            )
        };
        assert_eq!(
            open(file, false).unwrap_err(),
            format!("could not open {file}: file does not exist")
        );
        assert_eq!(started.get(), 0);
        open(file, true).expect("an existing file opens");
        open(URL, false).expect("a URL opens");
        assert_eq!(started.get(), 2);
    }

    #[test]
    fn a_failed_spawn_says_what_did_not_start() {
        let refusal = open_with(
            Platform::OtherUnix,
            |_| true,
            |_| true,
            URL,
            |_, _| Err(io::Error::new(io::ErrorKind::NotFound, "not found")),
        )
        .unwrap_err();
        assert_eq!(
            refusal,
            format!("could not open {URL}: xdg-open did not start (not found)")
        );
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error_not_a_panic() {
        assert!(spawn_detached("tsk-no-such-opener", &["x"]).is_err());
    }

    #[test]
    fn a_file_on_another_environment_never_reaches_the_opener() {
        let id = |id: &str| EnvId::parse(id).expect("id");
        let (here, there) = (id("here"), id("there"));
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&asked);
        let opener = Opener::new(move |target| {
            sink.lock().expect("sink").push(target.to_string());
            Ok(())
        });
        let artifact = |target: &str, env: Option<&EnvId>| Artifact {
            target: target.into(),
            label: None,
            by: "claude".into(),
            round: 0,
            at: std::time::SystemTime::UNIX_EPOCH,
            env: env.cloned(),
        };
        const FILE: &str = "/tmp/shot.png";
        // A board with no id of its own is not that environment either.
        for current in [Some(&here), None] {
            assert_eq!(
                opener.open(&artifact(FILE, Some(&there)), current),
                Err(format!(
                    "could not open {FILE}: the file is on environment there"
                ))
            );
        }
        assert!(asked.lock().expect("asked").is_empty());

        for (target, env, current) in [
            (FILE, None, None),
            (FILE, None, Some(&here)),
            (FILE, Some(&here), Some(&here)),
            (URL, Some(&there), Some(&here)),
        ] {
            assert_eq!(opener.open(&artifact(target, env), current), Ok(()));
        }
        assert_eq!(*asked.lock().expect("asked"), [FILE, FILE, FILE, URL]);
    }
}
