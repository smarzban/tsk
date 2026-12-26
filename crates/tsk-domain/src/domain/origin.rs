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
        let (host, port, path) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let own_port = match scheme.to_ascii_lowercase().as_str() {
                    "file" => return None,
                    "ssh" | "git+ssh" | "ssh+git" => Some(22),
                    "https" => Some(443),
                    "http" => Some(80),
                    "git" => Some(9418),
                    _ => None,
                };
                // Nothing is cut off before the host is known: what a `?`, `#` or `/` ends may
                // be a password.
                let end = rest.find(['/', '?', '#'])?;
                let path = rest[end..].strip_prefix('/')?;
                let (host, port) = host_and_port(without_user(&rest[..end]))?;
                (host, port.filter(|port| Some(*port) != own_port), path)
            }
            None => {
                let (authority, path) = split_scp(url)?;
                // `user:password@host` reads as a path on the host `user`.
                let before = &url[..url.len() - path.len()];
                if path.contains('@') && !before.contains('@') {
                    return None;
                }
                let (host, port) = host_and_port(without_user(&authority))?;
                (host, port.filter(|port| *port != 22), path)
            }
        };
        let path = repository_path(path)?;
        Some(Self(match port {
            Some(port) => format!("{host}:{port}/{path}"),
            None => format!("{host}/{path}"),
        }))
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

/// The repository's path without what a query or fragment adds, `.git` and outer slashes. An `@` is
/// part of a name only when nothing after it could be the path of a host: the host itself would
/// then be part of a password.
fn repository_path(path: &str) -> Option<&str> {
    let end = path.find(['?', '#']).unwrap_or(path.len());
    let (path, rest) = path.split_at(end);
    let after = path.split_once('@').map_or("", |(_, after)| after);
    if after.contains(['/', ':', '@']) || rest.contains('@') {
        return None;
    }
    let path = path.trim_matches('/');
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
            ("https://example.com/Team/App@v2", "example.com/Team/App@v2"),
            ("git@example.com:Team/App@v2.git", "example.com/Team/App@v2"),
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
            "https://tok/en@github.com:8443",
            "https://tok/en?x@github.com/o/r",
            "https://tok/en#x@github.com/o/r",
            "https://tok/en?x#y@github.com/o/r",
            "https://tok?en/x@github.com/o/r",
            "https://tok#en/x@github.com/o/r",
            "https://tok/a@b.git?x@github.com/o/r",
            "sam:s3cret@github.com:owner/repo",
            "sam:s3cret@github.com",
        ] {
            assert_eq!(read(url), None, "{url}");
        }
    }
}
