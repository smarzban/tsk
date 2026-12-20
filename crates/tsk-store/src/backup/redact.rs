//! Credential redaction and URL decoding helpers for backup locations and errors.

use super::config::Target;

/// `url` without the credentials of its `scheme://userinfo@` part, or `None` when it has
/// none. A user name alone stays for ssh (`ssh://git@host/…`), where it is not a secret;
/// over http(s) a bare user name is often a token, so it goes too. scp-style `git@host:path`
/// carries no password and is left as is.
pub fn without_credentials(url: &str) -> Option<String> {
    let (scheme, kept, host) = credentials(url)?;
    let kept = kept.map(|user| format!("{user}@")).unwrap_or_default();
    Some(format!("{scheme}://{kept}{host}"))
}

/// `url` as tsk prints it: the credentials [`without_credentials`] removes read `***`
/// (`https://***@host/…`, `ssh://git:***@host/…`). Anything else is shown as written.
pub fn shown_location(url: &str) -> String {
    match credentials(url) {
        Some((scheme, Some(user), host)) => format!("{scheme}://{user}:***@{host}"),
        Some((scheme, None, host)) => format!("{scheme}://***@{host}"),
        None => url.to_string(),
    }
}

/// `text` with every URL in it shown as [`shown_location`] shows it: git's messages quote
/// the URL they failed on, credentials included. Only a URL's authority (up to the first
/// `/`, `?`, `#`, or space) is rewritten, so quotes and other characters a password may
/// hold never cut a credential short.
pub fn redacted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        // The scheme token is an ASCII suffix, so `start` is a char boundary.
        let prefix = &rest[..at];
        let start = prefix.len() - scheme_token(prefix).len();
        let authority = at + 3;
        let end = rest[authority..]
            .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .map_or(rest.len(), |index| authority + index);
        out.push_str(&rest[..start]);
        out.push_str(&shown_location(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// `error`, from a git call on `target`, as tsk records and prints it: [`redacted`], and
/// with the target's credentials gone even where git quotes them outside a URL
/// (`unable to look up me:token@host`).
pub(super) fn target_error(target: &Target, error: String) -> String {
    let error = redacted(&error);
    let userinfo = credentials(&target.location).and_then(|_| {
        let rest = target.location.split_once("://")?.1;
        let authority = rest.split(['/', '?', '#']).next()?;
        Some(authority.rsplit_once('@')?.0).filter(|userinfo| !userinfo.is_empty())
    });
    match userinfo {
        Some(userinfo) => error.replace(&format!("{userinfo}@"), "***@"),
        None => error,
    }
}

/// A `url` whose `scheme://userinfo@` part holds a secret, split into its scheme, the user
/// name a redaction keeps, and the rest from the host on. `None` when it holds no secret.
fn credentials(url: &str) -> Option<(&str, Option<&str>, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (userinfo, _) = rest[..authority_end].rsplit_once('@')?;
    let host = &rest[userinfo.len() + 1..];
    // `scheme` is every byte before `://`, including a leading space. http(s) is
    // the trailing scheme token, the same scan `redacted` uses, so that prefix
    // cannot leave a bare token in place. The raw prefix is what we return: a
    // leading space stays, and `é://` still reconstructs.
    let token = scheme_token(scheme);
    let http = token.eq_ignore_ascii_case("http") || token.eq_ignore_ascii_case("https");
    let kept = match userinfo.split_once(':') {
        None if !http => return None,
        Some((user, _)) if !http && !user.is_empty() => Some(user),
        _ => None,
    };
    Some((scheme, kept, host))
}

/// Trailing ASCII scheme run in `prefix` (`https` in ` https`, empty in `é`).
/// Shared by [`credentials`] and [`redacted`] so the two cannot disagree on
/// where a scheme starts.
pub(super) fn scheme_token(prefix: &str) -> &str {
    let start = prefix
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .last()
        .map_or(prefix.len(), |(index, _)| index);
    &prefix[start..]
}

pub(super) fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes
            .get(index + 1..index + 3)
            .filter(|_| bytes[index] == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
