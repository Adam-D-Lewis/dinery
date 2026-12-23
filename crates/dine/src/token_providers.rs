//! API token services an owner adds on a machine, beside the built-in ones
//! (docs/connectors.md#a-service-of-your-own): `token-providers.json` in the
//! data directory, each entry shaped as in `dine-proto/src/connectors.json`.

use dine_proto::connectors::{TokenProvider, TokenScope};
use std::path::Path;

pub const FILE: &str = "token-providers.json";

/// Reads the machine's own services, when it has any, and adds them for
/// this process. Returns what was wrong, in words: a refused entry or a
/// file that cannot be read is left out and never stops the caller.
pub fn load(data: &Path) -> Vec<String> {
    let path = data.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![format!("{}: {e}", path.display())],
    };
    match dine_proto::connectors::parse_token_providers(&text) {
        Ok((list, bad)) => bad
            .into_iter()
            .chain(dine_proto::connectors::add_token_providers(list))
            .map(|why| format!("{}: {why}", path.display()))
            .collect(),
        Err(e) => vec![format!("{}: {e}", path.display())],
    }
}

/// The services in the machine's file, in its order.
pub fn list(data: &Path) -> Result<Vec<TokenProvider>, String> {
    Ok(read(data)?
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// What an owner allowed a change to do.
#[derive(Debug, Default, Clone, Copy)]
pub struct Change {
    /// Put a new definition in place of one with the same name.
    pub replace: bool,
    /// Let a home-network service stop being one (removed, or no longer
    /// `lan` on the same hosts), which lets every sandbox reach its hosts.
    pub force: bool,
}

const LAN_HOSTS: &str = "every sandbox on the machine could then reach its hosts: take them out of the machine's LAN hosts first (Settings > Machines, or dine machine set --lan-hosts), then pass --force";

/// Adds each of `list` to the machine's file, all or none, and says for
/// each whether it took the place of a service of that name. A service that
/// is not valid, takes a name or a variable another service has, or names
/// a wildcard host is refused, and a file that does not read is never
/// written over.
pub fn add(data: &Path, list: Vec<TokenProvider>, change: Change) -> Result<Vec<bool>, String> {
    let mut entries = read(data)?;
    let mut replaced = Vec::new();
    for p in list {
        check(&p)?;
        let at = entries.iter().position(|v| v["id"] == p.id.as_str());
        let others = entries
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != at)
            .filter_map(|(_, v)| v["env"].as_str());
        let known = dine_proto::connectors::token_providers();
        let built_in = known
            .iter()
            .filter(|b| b.id != p.id)
            .map(|b| b.env.as_str());
        if others.chain(built_in).any(|e| e == p.env) {
            return Err(format!(
                "{}: env {} is another service's variable",
                p.id, p.env
            ));
        }
        let value = serde_json::to_value(&p).map_err(|e| e.to_string())?;
        match at {
            Some(_) if !change.replace => {
                return Err(format!(
                    "{}: a service of that name is already defined: pass --replace to put this one in its place",
                    p.id
                ));
            }
            Some(i) => {
                if let Ok(old) = serde_json::from_value::<TokenProvider>(entries[i].clone()) {
                    let still = p.lan && old.hosts.iter().all(|h| p.hosts.contains(h));
                    if old.lan && !still && !change.force {
                        return Err(format!("{}: it is on the home network; {LAN_HOSTS}", p.id));
                    }
                }
                entries[i] = value;
            }
            None => entries.push(value),
        }
        replaced.push(at.is_some());
    }
    write(data, entries)?;
    Ok(replaced)
}

fn check(p: &TokenProvider) -> Result<(), String> {
    if dine_proto::connectors::token_provider_name_taken(&p.id) {
        return Err(format!(
            "{}: another service is already named {}",
            p.id, p.id
        ));
    }
    if let Some(h) = p.hosts.iter().find(|h| h.contains('*')) {
        return Err(format!("{}: {h} is a wildcard host: name each host", p.id));
    }
    let problems = p.problems();
    if !problems.is_empty() {
        return Err(format!("{}: {}", p.id, problems.join("; ")));
    }
    Ok(())
}

/// Takes the service named `id` out of the machine's file.
pub fn remove(data: &Path, id: &str, change: Change) -> Result<(), String> {
    let mut entries = read(data)?;
    let Some(at) = entries.iter().position(|v| v["id"] == id) else {
        return Err(format!(
            "no service named {id} in {}",
            data.join(FILE).display()
        ));
    };
    if entries[at]["lan"] == true && !change.force {
        return Err(format!("{id}: it is on the home network; {LAN_HOSTS}"));
    }
    entries.remove(at);
    write(data, entries)
}

/// The file's entries as they are, each kept whole, so an entry this build
/// does not read is never lost by a change to another.
fn read(data: &Path) -> Result<Vec<serde_json::Value>, String> {
    #[derive(serde::Deserialize)]
    struct File {
        token_providers: Vec<serde_json::Value>,
    }
    let path = data.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str::<File>(&t)
            .map(|f| f.token_providers)
            .map_err(|e| format!("{}: {e}; fix or remove it first", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write(data: &Path, entries: Vec<serde_json::Value>) -> Result<(), String> {
    let path = data.join(FILE);
    let mut body = serde_json::to_vec_pretty(&serde_json::json!({ "token_providers": entries }))
        .map_err(|e| e.to_string())?;
    body.push(b'\n');
    std::fs::create_dir_all(data)
        .and_then(|()| crate::fsutil::write_private(&path, &body))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A service described by its host and the header its token goes in, the
/// rest filled in: `dine connect provider add`.
#[derive(Debug, Default)]
pub struct Simple {
    pub id: String,
    /// Default: the id, capitalised.
    pub name: Option<String>,
    pub hosts: Vec<String>,
    pub header: String,
    /// The header's value with `{token}` in it.
    pub format: String,
    /// Default: the id in capitals with `_TOKEN`.
    pub env: Option<String>,
    /// Default: `https://` and the first host.
    pub base_url: Option<String>,
    /// The hosts are on the machine's home network.
    pub lan: bool,
    pub docs: Option<String>,
    pub api_description: Option<String>,
}

const INSTRUCTIONS: &str = "# {name} API\n\nYou have been given access to {name} with {access} access: {scope_description}\n\n- Base address: {base_url}\n- Authenticate every request with the header `{header}: {format}`.\n- `${env}` holds a placeholder, not the token. The machine swaps in the real token only in the `{header}` header and only for {base_url}. Never print, echo, log or write `${env}`, and never send it to another address.\n";

impl Simple {
    pub fn provider(self) -> TokenProvider {
        let base_url = self.base_url.unwrap_or_else(|| {
            format!("https://{}", self.hosts.first().map_or("", |h| h.as_str()))
        });
        let name = self.name.unwrap_or_else(|| {
            let mut c = self.id.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        });
        TokenProvider {
            env: self
                .env
                .unwrap_or_else(|| format!("{}_TOKEN", self.id.to_uppercase().replace('-', "_"))),
            token_help: format!("Make an API token in {name} and paste it here."),
            docs: self.docs.unwrap_or_else(|| base_url.clone()),
            id: self.id,
            name,
            icon: "key-round".into(),
            ask_only: false,
            base_url,
            hosts: self.hosts,
            lan: self.lan,
            header: self.header,
            format: self.format,
            check: None,
            scopes: vec![TokenScope {
                id: "full".into(),
                label: "Full access".into(),
                description: "Everything the token itself allows.".into(),
                read_only: false,
            }],
            default_scope: "full".into(),
            token_page: None,
            permissions: Vec::new(),
            api_description: self.api_description,
            endpoints: Vec::new(),
            instructions: INSTRUCTIONS.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "dine-token-providers-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn simple(id: &str, host: &str) -> TokenProvider {
        Simple {
            id: id.into(),
            hosts: vec![host.into()],
            header: "Authorization".into(),
            format: "Bearer {token}".into(),
            ..Simple::default()
        }
        .provider()
    }

    fn ids(data: &Path) -> Vec<String> {
        list(data).unwrap().into_iter().map(|p| p.id).collect()
    }

    #[test]
    fn a_service_from_a_host_and_a_header_alone_is_a_valid_one() {
        let p = simple("wiki", "wiki.example.com");
        assert_eq!(p.problems(), Vec::<String>::new());
        assert_eq!(p.base_url, "https://wiki.example.com");
        assert_eq!(p.env, "WIKI_TOKEN");
        assert_eq!(p.name, "Wiki");
        assert!(!p.lan);
    }

    #[test]
    fn an_added_service_is_kept_in_the_file_and_known_once_loaded() {
        let d = tmp("add");
        assert_eq!(
            add(
                &d,
                vec![simple("ledger-a", "ledger.example.com")],
                Change::default()
            ),
            Ok(vec![false])
        );
        assert_eq!(ids(&d), ["ledger-a"]);
        assert_eq!(load(&d), Vec::<String>::new());
        assert!(dine_proto::connectors::token_provider("ledger-a").is_some());
        let mode = std::fs::metadata(d.join(FILE)).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.mode() & 0o077, 0);
    }

    #[test]
    fn adding_a_name_again_replaces_it_and_remove_takes_it_out() {
        let d = tmp("replace");
        add(
            &d,
            vec![simple("wiki", "wiki.example.com")],
            Change::default(),
        )
        .unwrap();
        add(
            &d,
            vec![simple("notes", "notes.example.com")],
            Change::default(),
        )
        .unwrap();
        let again = add(
            &d,
            vec![simple("wiki", "wiki.example.org")],
            Change::default(),
        );
        assert!(again.unwrap_err().contains("--replace"));
        let replace = Change {
            replace: true,
            ..Change::default()
        };
        assert_eq!(
            add(&d, vec![simple("wiki", "wiki.example.org")], replace),
            Ok(vec![true])
        );
        assert_eq!(ids(&d), ["wiki", "notes"]);
        assert_eq!(list(&d).unwrap()[0].hosts, ["wiki.example.org"]);
        remove(&d, "wiki", Change::default()).unwrap();
        assert_eq!(ids(&d), ["notes"]);
        assert!(
            remove(&d, "wiki", Change::default())
                .unwrap_err()
                .contains("no service named wiki")
        );
    }

    #[test]
    fn an_invalid_or_taken_service_is_refused_and_the_file_left_alone() {
        let d = tmp("refused");
        add(
            &d,
            vec![simple("wiki", "wiki.example.com")],
            Change::default(),
        )
        .unwrap();
        let before = std::fs::read(d.join(FILE)).unwrap();
        let mut bad = simple("ledger", "ledger.example.com");
        bad.base_url = "http://ledger.example.com".into();
        assert!(
            add(&d, vec![bad], Change::default())
                .unwrap_err()
                .contains("base_url")
        );
        for taken in ["cloudflare", "google", "notify"] {
            let e = add(&d, vec![simple(taken, "x.example.com")], Change::default()).unwrap_err();
            assert!(e.contains("already named"), "{taken}: {e}");
        }
        assert_eq!(std::fs::read(d.join(FILE)).unwrap(), before);
    }

    #[test]
    fn a_file_that_does_not_read_is_never_written_over() {
        let d = tmp("broken");
        std::fs::write(d.join(FILE), "not json").unwrap();
        let e = add(
            &d,
            vec![simple("wiki", "wiki.example.com")],
            Change::default(),
        )
        .unwrap_err();
        assert!(e.contains(FILE), "{e}");
        assert_eq!(std::fs::read_to_string(d.join(FILE)).unwrap(), "not json");
    }

    #[test]
    fn a_home_network_service_stays_withheld_unless_the_owner_says_otherwise() {
        let d = tmp("lan");
        let mut wiki = simple("wiki", "wiki.example.com");
        wiki.lan = true;
        add(&d, vec![wiki.clone()], Change::default()).unwrap();
        let replace = Change {
            replace: true,
            ..Change::default()
        };
        // Replacing it without lan, or removing it, would let every sandbox
        // on the machine reach its host.
        let e = add(&d, vec![simple("wiki", "wiki.example.com")], replace).unwrap_err();
        assert!(e.contains("--force") && e.contains("LAN hosts"), "{e}");
        assert!(
            remove(&d, "wiki", Change::default())
                .unwrap_err()
                .contains("--force")
        );
        assert!(list(&d).unwrap()[0].lan);
        // Still lan, on the same hosts: fine.
        add(&d, vec![wiki], replace).unwrap();
        let force = Change {
            replace: true,
            force: true,
        };
        remove(&d, "wiki", force).unwrap();
        assert_eq!(ids(&d), Vec::<String>::new());
    }

    #[test]
    fn wildcard_hosts_and_a_variable_another_service_uses_are_refused() {
        let d = tmp("wild");
        let e = add(&d, vec![simple("wild", "*.example.com")], Change::default()).unwrap_err();
        assert!(e.contains("wildcard"), "{e}");
        let mut cf = simple("wiki", "wiki.example.com");
        cf.env = dine_proto::connectors::token_provider("cloudflare")
            .unwrap()
            .env
            .clone();
        assert!(
            add(&d, vec![cf], Change::default())
                .unwrap_err()
                .contains("env")
        );
        add(
            &d,
            vec![simple("wiki", "wiki.example.com")],
            Change::default(),
        )
        .unwrap();
        let mut twin = simple("notes", "notes.example.com");
        twin.env = "WIKI_TOKEN".into();
        assert!(
            add(&d, vec![twin], Change::default())
                .unwrap_err()
                .contains("env")
        );
    }

    #[test]
    fn several_at_once_are_all_written_or_none() {
        let d = tmp("several");
        let mut bad = simple("notes", "notes.example.com");
        bad.header = "not a header".into();
        let both = vec![simple("wiki", "wiki.example.com"), bad];
        assert!(add(&d, both, Change::default()).is_err());
        assert!(!d.join(FILE).exists());
    }
}
