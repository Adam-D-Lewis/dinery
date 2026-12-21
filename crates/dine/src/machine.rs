//! This machine's own settings (`dine_proto::MachineSettings`), kept by
//! dined in `machine.json`: what its sandboxes may reach on its network and
//! which models Pi offers there. Each owner sets them at run time with
//! `dine machine set` or in Settings > Machines; none are built in.

use dine_proto::MachineSettings;
use std::path::Path;

/// More hosts than a home network needs.
const MAX_HOSTS: usize = 32;
const MAX_MODELS_BYTES: usize = 256 * 1024;

/// The settings as kept: hosts lower-cased and listed once, blank values
/// unset. Refused, in plain words, when they cannot work.
pub fn check(s: MachineSettings) -> Result<MachineSettings, String> {
    let mut hosts: Vec<String> = Vec::new();
    for h in &s.lan_hosts {
        let h = h.trim().to_ascii_lowercase();
        let ok = h.parse::<std::net::IpAddr>().is_ok()
            || (!h.starts_with("*.") && crate::policy::valid_domain(&h));
        if !ok {
            return Err(format!(
                "LAN host {h:?} is not a host name or address (no wildcards, ranges or ports)"
            ));
        }
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    if hosts.len() > MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} LAN hosts"));
    }
    let blank = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let pi_models = blank(s.pi_models);
    let providers = match &pi_models {
        None => serde_json::Map::new(),
        Some(m) if m.len() > MAX_MODELS_BYTES => {
            return Err(format!(
                "Pi models.json is over {} KiB",
                MAX_MODELS_BYTES / 1024
            ));
        }
        Some(m) => {
            let v: serde_json::Value =
                serde_json::from_str(m).map_err(|e| format!("Pi models.json is not JSON: {e}"))?;
            match v.get("providers") {
                Some(serde_json::Value::Object(p)) => p.clone(),
                _ => return Err("Pi models.json needs a \"providers\" object".into()),
            }
        }
    };
    let pi_default_model = blank(s.pi_default_model);
    if let Some(d) = &pi_default_model {
        let Some((provider, model)) = d
            .split_once('/')
            .filter(|(p, m)| !p.is_empty() && !m.is_empty())
        else {
            return Err(format!("Pi default model {d:?} must be provider/model"));
        };
        // A provider of Pi's own (anthropic, say) is not in models.json.
        if let Some(p) = providers.get(provider) {
            let listed = p["models"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["id"] == model));
            if !listed {
                return Err(format!("Pi provider {provider} has no model {model}"));
            }
        }
    }
    if let Some(m) = s.memory_grow_max_mib
        && (m < 512 || !m.is_multiple_of(128))
    {
        return Err(format!(
            "the auto-grow ceiling is {m} MB; it must be at least 512 MB, in steps of 128 MB"
        ));
    }
    if let Some(m) = s.stall_minutes
        && !(1..=24 * 60).contains(&m)
    {
        return Err(format!(
            "the stall window is {m} minutes; it must be 1 to 1440"
        ));
    }
    if s.sandbox_cpus == Some(0) {
        return Err("a new sandbox needs at least 1 CPU".into());
    }
    if let Some(m) = s.sandbox_memory_mib
        && (m < 512 || !m.is_multiple_of(128))
    {
        return Err(format!(
            "a new sandbox's memory is {m} MB; it must be at least 512 MB, in steps of 128 MB"
        ));
    }
    let mut networks: Vec<dine_proto::MachineNetwork> = Vec::new();
    for n in s.networks {
        let Some(name) = dine_proto::network_name(&n.name) else {
            return Err(format!(
                "{:?} is not a network name: use a-z, 0-9 and -, up to 32 characters",
                n.name
            ));
        };
        if networks.iter().any(|m| m.name == name) {
            return Err(format!("network {name} is listed twice"));
        }
        let mut cidrs: Vec<String> = Vec::new();
        for c in &n.cidrs {
            let Some(c) = dine_proto::private_cidr(c) else {
                return Err(format!(
                    "network {name}: {c:?} is not a private address range such as 10.20.0.0/24 (RFC 1918, 100.64.0.0/10 or fc00::/7, no host bits)"
                ));
            };
            if !cidrs.contains(&c) {
                cidrs.push(c);
            }
        }
        if cidrs.is_empty() {
            return Err(format!("network {name} needs at least one range"));
        }
        networks.push(dine_proto::MachineNetwork {
            name,
            kind: n.kind,
            cidrs,
        });
    }
    if networks.len() > MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} networks"));
    }
    Ok(MachineSettings {
        networks,
        pi_models,
        pi_default_model,
        lan_hosts: hosts,
        memory_grow_max_mib: s.memory_grow_max_mib,
        stall_minutes: s.stall_minutes,
        sandbox_cpus: s.sandbox_cpus,
        sandbox_memory_mib: s.sandbox_memory_mib,
    })
}

/// The kept settings, or none when there are none yet. Unreadable ones are
/// logged and treated as none, so dined still starts.
pub fn load(path: &Path) -> MachineSettings {
    let Ok(bytes) = std::fs::read(path) else {
        return MachineSettings::default();
    };
    match serde_json::from_slice(&bytes)
        .map_err(|e| e.to_string())
        .and_then(check)
    {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("{}: {e}; using no machine settings", path.display());
            MachineSettings::default()
        }
    }
}

pub fn save(path: &Path, s: &MachineSettings) -> std::io::Result<()> {
    crate::fsutil::write_private(path, &serde_json::to_vec_pretty(s)?)
}

/// The host of Pi model `model` (`provider/model`) from a machine's Pi
/// `models.json`: its provider's `baseUrl`. `None` for one of Pi's own
/// providers, which the file does not list.
pub fn pi_model_host(pi_models: Option<&str>, model: &str) -> Option<String> {
    let (provider, _) = model.split_once('/')?;
    let v: serde_json::Value = serde_json::from_str(pi_models?).ok()?;
    let url = v
        .get("providers")?
        .get(provider)?
        .get("baseUrl")?
        .as_str()?;
    crate::models::url_host(url)
}

/// This machine's operating system, read once: `/etc/os-release` (else
/// `/usr/lib/os-release`) on Linux, `sw_vers` on macOS.
pub fn this_os() -> dine_proto::HostOs {
    static OS: std::sync::OnceLock<dine_proto::HostOs> = std::sync::OnceLock::new();
    OS.get_or_init(|| {
        let arch = std::env::consts::ARCH;
        if cfg!(target_os = "macos") {
            let out = std::process::Command::new("sw_vers").output();
            let text = out
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            return dine_proto::HostOs::from_sw_vers(&text, arch);
        }
        let text = std::fs::read_to_string("/etc/os-release")
            .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
            .unwrap_or_default();
        dine_proto::HostOs::from_os_release(&text, arch)
    })
    .clone()
}
