//! What a clone's `origin` remote says it is a clone of.

use serde::{Deserialize, Serialize};

/// `host[:port]/path` of a repository, so its ssh and https addresses are one text. The host is
/// lowercase and the path keeps its case; a port stays unless it is the scheme's own. Never holds
/// a user name, password, query or fragment.
///
/// A hint for finding clones of one repository. Anyone can write any address into a clone, so it
/// says nothing about who may do what there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RepositoryOrigin(String);

impl RepositoryOrigin {
    /// Read a remote's address. `None` for a path, which names a repository on its own machine
    /// only, and for an address that does not parse or may hold part of a password past its host.
    pub fn of_url(url: &str) -> Option<Self> {
        let url = url.trim();
        let address = url.split_once("://").filter(|(word, _)| is_scheme(word));
        let (host, port, path, at_sign) = match address {
            Some((scheme, rest)) => {
                let scheme = scheme.to_ascii_lowercase();
                let ssh = matches!(scheme.as_str(), "ssh" | "git+ssh" | "ssh+git");
                let own_port = match scheme.as_str() {
                    "file" => return None,
                    _ if ssh => Some(22),
                    "https" => Some(443),
                    "http" => Some(80),
                    "git" => Some(9418),
                    _ => None,
                };
                // Nothing is cut off before the host is known: what a `?`, `#` or `/` ends may
                // be a password.
                let end = rest.find(['/', '?', '#'])?;
                let path = rest[end..].strip_prefix('/')?;
                let authority = &rest[..end];
                // Elsewhere the user may be the first part of a token with an `@` in it.
                let named = |(user, _): (&str, &str)| ssh && !user.contains(':');
                let at_sign = match authority.rsplit_once('@').is_some_and(named) {
                    true => AtSign::Anywhere,
                    false => AtSign::InLaterName,
                };
                let (host, port) = host_and_port(without_user(authority))?;
                let port = port.filter(|port| Some(*port) != own_port);
                (host, port, path, at_sign)
            }
            None => {
                let (authority, path) = split_scp(url)?;
                // `user:password@host` reads as a path on the host `user`.
                let at_sign = match url[..url.len() - path.len()].contains('@') {
                    true => AtSign::Anywhere,
                    false => AtSign::Nowhere,
                };
                let (host, port) = host_and_port(without_user(&authority))?;
                (host, port.filter(|port| *port != 22), path, at_sign)
            }
        };
        let path = repository_path(path, at_sign)?;
        Some(Self(match port {
            Some(port) => format!("{host}:{port}/{path}"),
            None => format!("{host}/{path}"),
        }))
    }

    /// Read what [`Self::as_str`] gave. `None` for any text it does not give.
    pub fn parse(text: &str) -> Option<Self> {
        // The one scheme whose own port no such text can have, with a user: only then may the
        // first name of the path have an `@`, and an address with one gave such a text.
        Self::of_url(&format!("ssh://git@{text}")).filter(|origin| origin.0 == text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RepositoryOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a word is a URL's scheme (RFC 3986). What stands before a `://` further on is not.
fn is_scheme(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_alphabetic())
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// Where an `@` in a path is part of a name. Anywhere else it may end a password, and what was
/// read as the host is then the start of that password.
#[derive(Clone, Copy)]
enum AtSign {
    /// The address names its user before the host.
    Anywhere,
    /// Past the first name, with nothing after it that could be the path or port of a host.
    InLaterName,
    Nowhere,
}

/// The repository's path without what a query or fragment adds, `.git` and outer slashes. `None`
/// when it may hold a password: an `@` where `at_sign` has none, or an address of its own.
fn repository_path(path: &str, at_sign: AtSign) -> Option<&str> {
    let end = path.find(['?', '#']).unwrap_or(path.len());
    let (path, rest) = path.split_at(end);
    let path = path.trim_matches('/');
    let is_name = path
        .split_once('@')
        .is_none_or(|(before, after)| match at_sign {
            AtSign::Anywhere => true,
            AtSign::InLaterName => before.contains('/') && !after.contains(['/', ':', '@']),
            AtSign::Nowhere => false,
        });
    if !is_name || rest.contains('@') || path.contains("://") {
        return None;
    }
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let odd = path.starts_with(':') || path.chars().any(char::is_control);
    (!path.is_empty() && !odd).then_some(path)
}

fn without_user(authority: &str) -> &str {
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

/// `[user@]host:path`, `user@[host:port]:path` or `[user@host:port]:path`, as Git reads them,
/// with the authority written as a URL has it. `None` for a path: its colon ends a drive letter
/// or comes after a slash.
fn split_scp(url: &str) -> Option<(String, &str)> {
    let bracketed = url
        .find("]:")
        .filter(|end| url[..*end].contains('[') && !url[..*end].contains(['/', '\\']));
    let Some(end) = bracketed else {
        return url
            .split_once(':')
            .filter(|(host, _)| host.len() > 1 && !host.contains(['/', '\\']))
            .map(|(host, path)| (host.to_string(), path));
    };
    let inside = url[..end].replacen('[', "", 1);
    let host = without_user(&inside);
    // More than one colon is an IPv6 address, which has no port in this form.
    let authority = if host.matches(':').count() > 1 {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Some((authority, &url[end + 2..]))
}

/// The lowercase host, an IPv6 one in its brackets, and the port when there is one.
fn host_and_port(authority: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')? + 1;
        let port = &authority[end..];
        if !port.is_empty() && !port.starts_with(':') {
            return None;
        }
        (&authority[..end], port.trim_start_matches(':'))
    } else {
        authority.split_once(':').unwrap_or((authority, ""))
    };
    let port = match port {
        "" => None,
        port => Some(port.parse().ok()?),
    };
    let odd = |letter: char| {
        letter.is_whitespace() || letter.is_control() || matches!(letter, '/' | '\\' | '@')
    };
    (!host.is_empty() && !host.contains(odd)).then(|| (host.to_ascii_lowercase(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(url: &str) -> Option<String> {
        RepositoryOrigin::of_url(url).map(|origin| origin.to_string())
    }

    #[test]
    fn every_address_of_one_repository_is_one_origin_without_credentials() {
        for url in [
            "git@github.com:owner/repo.git",
            "github.com:owner/repo",
            "[git@github.com:22]:owner/repo",
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo.git/",
            "https://GitHub.com:443/owner/repo",
            "http://github.com:80/owner/repo",
            "https://github.com:/owner/repo",
            "https://sam:s3cret@github.com/owner/repo/",
            "https://s3cret@github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git",
            "SSH://git@github.com/owner/repo.git",
            "https://github.com/owner/repo.git?token=s3cret",
            "https://github.com/owner/repo#s3cret",
        ] {
            assert_eq!(read(url).as_deref(), Some("github.com/owner/repo"), "{url}");
        }
    }

    #[test]
    fn a_port_stays_unless_it_is_the_schemes_own_and_the_path_keeps_its_case() {
        for (url, origin) in [
            (
                "ssh://git@git.example.com:2222/Team/App.git",
                "git.example.com:2222/Team/App",
            ),
            (
                "git@[git.example.com:2222]:Team/App.git",
                "git.example.com:2222/Team/App",
            ),
            (
                "https://sam:s3cret@Git.Example.com:8443/Team/App",
                "git.example.com:8443/Team/App",
            ),
            ("git://example.org:9418/Team/App", "example.org/Team/App"),
            ("git://example.org/Team/App", "example.org/Team/App"),
            ("git://example.org:22/Team/App", "example.org:22/Team/App"),
            // An `@` in the name of the repository.
            (
                "ssh://git@example.com:2222/Team/App@v2.git",
                "example.com:2222/Team/App@v2",
            ),
            (
                "ssh://git@example.com:2222/@org/repo.git",
                "example.com:2222/@org/repo",
            ),
            (
                "https://example.com/Team/App@v2.git",
                "example.com/Team/App@v2",
            ),
            ("git@example.com:Team/App@v2.git", "example.com/Team/App@v2"),
            ("git@example.com:@org/repo.git", "example.com/@org/repo"),
            // The address in a query is not this one's.
            (
                "git@example.com:Team/App.git?next=https://internal.example/secret",
                "example.com/Team/App",
            ),
            // Another scheme's own port is not this one's.
            (
                "https://git.example.com:22/Team/App",
                "git.example.com:22/Team/App",
            ),
            (
                "ssh://git.example.com:443/Team/App",
                "git.example.com:443/Team/App",
            ),
            ("http://[::1]:3000/Team/App", "[::1]:3000/Team/App"),
            ("ssh://git@[::1]:22/Team/App", "[::1]/Team/App"),
            ("git@[::1]:Team/App", "[::1]/Team/App"),
            // In this form a number after the colon is a directory.
            ("git@git.example.com:2222/App", "git.example.com/2222/App"),
            ("git@Work-Alias:Owner/Repo.git", "work-alias/Owner/Repo"),
        ] {
            assert_eq!(read(url).as_deref(), Some(origin), "{url}");
        }
        assert_ne!(
            read("https://github.com/Owner/Repo"),
            read("https://github.com/owner/repo")
        );
    }

    #[test]
    fn what_an_origin_says_reads_as_that_origin_and_nothing_else_does() {
        for url in [
            "git@github.com:owner/repo.git",
            "ssh://git@h.example:443/a/b",
            "https://h.example:8022/a",
            "git@example.com:@org/repo.git",
            "ssh://git@example.com:2222/@org/repo@v2.git",
            "https://example.com/Team/App@v2.git",
        ] {
            let origin = RepositoryOrigin::of_url(url).expect("an address");
            assert_eq!(RepositoryOrigin::parse(origin.as_str()), Some(origin));
        }
        for text in [
            "",
            "github.com",
            "GitHub.com/a/b",
            "sam@h/a",
            "git@h/a",
            "h:22/a",
            "h/a.git",
            "h/a?b",
        ] {
            assert_eq!(RepositoryOrigin::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_path_or_a_broken_address_is_no_origin() {
        for url in [
            "/srv/repo.git",
            "../repo",
            "./a:b",
            r"C:\repos\a",
            "C:/repos/a",
            "file:///srv/repo.git",
            "https://github.com/",
            "https://github.com/.git",
            "https:///owner/repo",
            "ext::sh -c s3cret",
            "",
            // What a password with a `/` or `#` in it leaves behind.
            "https://sam:s3/cret@github.com/owner/repo",
            "https://sam:12/s3cret@github.com/owner/repo",
            "https://s3/cret@github.com/owner/repo",
            "https://sam:s3#cret@github.com/owner/repo",
            "https://user:p/w@github.com/o/r",
            "https://user:p?w@github.com/o/r",
            "https://user:a@b/c@github.com/o/r",
            "https://tok/en@github.com",
            "https://tok//en@github.com",
            "https://tok/en@github.com/o/r",
            "https://to@k/en@github.com/o/r",
            "https://tok/e/n@github.com/o/r",
            "https://tok/e/n@github.com:8443",
            "https://tok/e/n@x@github.com",
            "https://tok/en@github.com:8443",
            "ssh://sam:s3@c/ret@github.com/o/r",
            "https://tok/en?x@github.com/o/r",
            "https://tok/en#x@github.com/o/r",
            "https://tok/en?x#y@github.com/o/r",
            "https://tok?en/x@github.com/o/r",
            "https://tok#en/x@github.com/o/r",
            "https://tok/a@b.git?x@github.com/o/r",
            "sam:s3cret@github.com:owner/repo",
            "sam:s3cret@github.com",
            "sam:password@host",
            "sam:s3cret://github.com/owner/repo",
            "git@example.com:https://s3cret@github.com/owner/repo",
            "git@example.com:Team/App?next=https://s3cret@github.com/",
        ] {
            assert_eq!(read(url), None, "{url}");
        }
    }
}
