#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProjectError {
    #[error("{0:?} is not a repository URL dine accepts: use https://host/owner/repo")]
    BadUrl(String),
}

/// The directory name for a repository under `/workspace`. Accepts only
/// plain `https://` URLs, so git's `ext::`, `file://` and option-shaped
/// arguments never reach `git clone`.
pub fn project_name(url: &str) -> Result<String, ProjectError> {
    let bad = || ProjectError::BadUrl(url.to_owned());
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(bad());
    }
    let mut parts = rest.trim_end_matches('/').split('/');
    parts
        .next()
        .filter(|host| !host.is_empty())
        .ok_or_else(bad)?;
    let last = parts.next_back().ok_or_else(bad)?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    valid_name(name).then(|| name.to_owned()).ok_or_else(bad)
}

/// A project directory name: letters, digits, `.`, `_`, `-`, not starting with `.`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A branch name `git clone --branch` may take: git's own rules for a ref
/// name (`git check-ref-format --branch`), and never starting with `-`, so
/// it cannot be read as an option.
pub fn valid_branch(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 255
        && !b.starts_with('-')
        && b != "@"
        && !b.contains("..")
        && !b.contains("@{")
        && !b.ends_with('.')
        && !b
            .bytes()
            .any(|c| c.is_ascii_control() || b" ~^:?*[\\".contains(&c))
        && b.split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// The command that clones a project into `path`. With a branch, git checks
/// it out tracking `origin/<branch>`, so the agent's plain `git push` lands
/// on that branch (a pull request's head, on the fork when it is one).
pub fn clone_argv(url: &str, branch: Option<&str>, path: &str) -> Vec<String> {
    let mut argv = vec!["git", "clone", "-q"];
    if let Some(b) = branch {
        argv.extend(["--branch", b]);
    }
    argv.extend(["--", url, path]);
    argv.into_iter().map(str::to_owned).collect()
}

/// "owner/name" of a repository cloned from https://github.com/owner/name,
/// however the address is written.
pub fn github_repo(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = matches!(u.host_str()?, "github.com" | "www.github.com");
    if u.scheme() != "https"
        || !host
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    let mut path = u.path_segments()?.filter(|s| !s.is_empty());
    let (owner, name) = (path.next()?, path.next()?);
    let name = name.strip_suffix(".git").unwrap_or(name);
    (path.next().is_none() && valid_name(owner) && valid_name(name))
        .then(|| format!("{owner}/{name}"))
}

/// The same for a clone's origin, which may also be an SSH address or hold
/// a user's name and token.
pub fn github_origin(url: &str) -> Option<String> {
    let path = match url.split_once("://") {
        Some(("https" | "ssh", rest)) => {
            let (host, path) = rest.split_once('/')?;
            let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
            let host = host.strip_suffix(":443").unwrap_or(host);
            // GitHub's SSH over the HTTPS port.
            let host = match host.eq_ignore_ascii_case("ssh.github.com") {
                true => "github.com",
                false => host.strip_suffix(":22").unwrap_or(host),
            };
            format!("{host}/{path}")
        }
        Some(_) => return None,
        None => {
            let (host, path) = url.split_once(':')?;
            let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
            format!("{host}/{}", path.trim_start_matches('/'))
        }
    };
    github_repo(&format!("https://{path}"))
}
