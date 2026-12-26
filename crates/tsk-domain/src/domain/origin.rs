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
    /// only, and for an address that does not parse: part of it may be a password.
    pub fn of_url(url: &str) -> Option<Self> {
        let url = url.trim().split(['?', '#']).next()?;
        let (host, port, path) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let own_port = match scheme.to_ascii_lowercase().as_str() {
                    "file" => return None,
                    "ssh" | "git+ssh" | "ssh+git" => Some(22),
                    "https" => Some(443),
                    "http" => Some(80),
                    _ => None,
                };
                let (authority, path) = rest.split_once('/')?;
                let (host, port) = host_and_port(without_user(authority))?;
                (host, port.filter(|port| Some(*port) != own_port), path)
            }
            None => {
                let (authority, path) = split_scp(url)?;
                let (host, port) = host_and_port(without_user(&authority))?;
                (host, port.filter(|port| *port != 22), path)
            }
        };
        let path = path.trim_matches('/');
        let path = path
            .strip_suffix(".git")
            .unwrap_or(path)
            .trim_end_matches('/');
        // An `@` here follows a password with a `/` in it.
        if path.is_empty() || path.starts_with(':') || path.contains('@') {
            return None;
        }
        if path.chars().any(char::is_control) {
            return None;
        }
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
        ] {
            assert_eq!(read(url), None, "{url}");
        }
    }
}
