//! The one command tsk runs over ssh: `<tsk> serve --stdio` on Home.
//!
//! `ssh` joins its command words with spaces and hands them to the login shell there, so the
//! only word that varies, the path of `tsk`, is checked and quoted here. Everything else tsk
//! has to say travels inside messages.

use std::process::Command;

/// The program looked up on the other machine's `PATH` when no path is set.
pub const DEFAULT_REMOTE_TSK: &str = "tsk";

/// How long ssh has to connect. As short as over HTTPS, so that a machine that is offline finds out
/// soon.
const CONNECT_TIMEOUT: &str = "ConnectTimeout=3";

/// Whether `destination` is one word `ssh` reads as a place to log in: `box`, `sam@box`,
/// `ssh://sam@box:2222`. An option, a space, and whatever a shell reads (ssh may put the host
/// name in a `ProxyCommand`) refuse. The reason never quotes the value.
pub fn check_destination(destination: &str) -> Result<(), &'static str> {
    if destination.is_empty() {
        return Err("the ssh destination is empty");
    }
    if destination.starts_with('-') {
        return Err("the ssh destination must not start with -");
    }
    let plain = |c: char| {
        c.is_alphanumeric()
            || matches!(
                c,
                '@' | '.' | '_' | '-' | ':' | '/' | '[' | ']' | '%' | '+' | '\\'
            )
    };
    if !destination.chars().all(plain) {
        return Err("the ssh destination holds a character no host or user name has");
    }
    Ok(())
}

/// Whether `tsk` can name the program on the other machine: a command name, an absolute path,
/// or a path under `~/`.
pub fn check_remote_tsk(tsk: &str) -> Result<(), &'static str> {
    remote_program(tsk).map(drop)
}

/// `ssh -T -o BatchMode=yes -o ConnectTimeout=3 -- <destination> '<tsk> serve --stdio'`: no
/// terminal, and never a prompt, since its stdin and stdout carry the messages. A board answers its paired devices
/// there. Logging in proves nothing to it: [`crate::prove`] comes next, as over HTTPS.
pub fn ssh_home_command(destination: &str, tsk: Option<&str>) -> Result<Command, &'static str> {
    check_destination(destination)?;
    let program = remote_program(tsk.unwrap_or(DEFAULT_REMOTE_TSK))?;
    let mut command = Command::new("ssh");
    command
        .args(["-T", "-o", "BatchMode=yes", "-o", CONNECT_TIMEOUT, "--"])
        .arg(destination)
        .arg(format!("{program} serve --stdio"));
    Ok(command)
}

/// `tsk` as the first word of a command line of the login shell there.
fn remote_program(tsk: &str) -> Result<String, &'static str> {
    let simple = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+');
    if tsk.is_empty() || tsk.starts_with('-') || tsk.chars().any(char::is_control) {
        return Err("the tsk path is empty, starts with -, or holds a control character");
    }
    if let [drive, b':', b'\\' | b'/', ..] = tsk.as_bytes() {
        // cmd.exe or PowerShell there, which quote in different ways: only a word that needs no
        // quotes in either.
        return if drive.is_ascii_alphabetic()
            && tsk[3..]
                .chars()
                .all(|c| simple(c) || matches!(c, '\\' | '/' | '~'))
        {
            Ok(tsk.to_string())
        } else {
            Err("a Windows tsk path may hold only letters, digits, and _ - . + ~")
        };
    }
    if let Some(rest) = tsk.strip_prefix("~/") {
        // Outside the quotes, or the shell would not expand it.
        return Ok(format!("~/{}", quoted(rest)));
    }
    if tsk.starts_with('/') {
        return Ok(quoted(tsk));
    }
    if tsk.chars().all(simple) {
        return Ok(tsk.to_string());
    }
    Err("the tsk path must be a command name, an absolute path, or start with ~/")
}

/// One word of a Unix shell, quoted only when it has to be.
fn quoted(word: &str) -> String {
    let plain =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | ':' | '@');
    if !word.is_empty() && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(destination: &str, tsk: Option<&str>) -> Vec<String> {
        ssh_home_command(destination, tsk)
            .expect("command")
            .get_args()
            .map(|argument| argument.to_str().expect("utf-8").to_string())
            .collect()
    }

    #[test]
    fn the_command_line_is_fixed_but_for_the_destination_and_the_program() {
        assert_eq!(
            arguments("sam@box", None),
            [
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=3",
                "--",
                "sam@box",
                "tsk serve --stdio"
            ]
        );
        for (tsk, word) in [
            ("/home/sam/.local/bin/tsk", "/home/sam/.local/bin/tsk"),
            ("~/.local/bin/tsk", "~/.local/bin/tsk"),
            ("~/my bin/tsk", "~/'my bin/tsk'"),
            ("/opt/it's; reboot/tsk", r"'/opt/it'\''s; reboot/tsk'"),
            ("/opt/$(id)/tsk", "'/opt/$(id)/tsk'"),
            (r"C:\Users\sam\tsk.exe", r"C:\Users\sam\tsk.exe"),
        ] {
            assert_eq!(
                arguments("box", Some(tsk)).last().expect("command"),
                &format!("{word} serve --stdio")
            );
        }
    }

    #[test]
    fn a_program_that_is_not_one_path_refuses() {
        for tsk in [
            "",
            "-x",
            "tsk; reboot",
            "tsk $(id)",
            "bin/tsk",
            "~sam/tsk",
            "/opt/a\nb",
            r"C:\Program Files\tsk.exe",
            "C:/a&calc",
        ] {
            assert!(ssh_home_command("box", Some(tsk)).is_err(), "{tsk:?}");
        }
    }

    #[test]
    fn a_destination_is_a_host_and_never_an_option_or_shell_text() {
        for destination in [
            "box",
            "sam@box.example",
            "ssh://sam@box:2222",
            "sam@[fe80::1%eth0]",
            r"CORP\sam@box",
        ] {
            assert_eq!(check_destination(destination), Ok(()), "{destination}");
        }
        for destination in [
            "",
            "-oProxyCommand=id",
            "box id",
            "box\n",
            "$(id)@box",
            "`id`",
            "a;b",
            "a|b",
            "'box'",
        ] {
            assert!(check_destination(destination).is_err(), "{destination:?}");
            assert!(
                ssh_home_command(destination, None).is_err(),
                "{destination:?}"
            );
        }
    }
}
