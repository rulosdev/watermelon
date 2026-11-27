//! First-run discovery and imports from other clients. Nothing here writes anything:
//! every function returns records for a preview, and secrets are never imported.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::invalid;
use crate::keys::FoundKey;
use crate::model::{Folder, Host, KnownHost, Library, Tunnel, TunnelKind, new_id, now_ms};
use crate::sshconfig::SshConfigHost;

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SourceScan {
    /// "sshConfig" | "knownHosts" | "putty" | "filezilla" | "keys"
    pub source: String,
    pub path: Option<String>,
    pub found: bool,
    pub count: usize,
    pub detail: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportScan {
    pub sources: Vec<SourceScan>,
    pub ssh_config_hosts: Vec<SshConfigHost>,
    pub keys: Vec<FoundKey>,
    pub unsupported_options: Vec<String>,
}

/// Size limit for any file read during an import.
pub const MAX_IMPORT_FILE: u64 = 16 * 1024 * 1024;
/// Upper bound on records taken from one import.
const MAX_RECORDS: usize = 10_000;

/// Where the importable files live.
#[derive(Clone, Debug)]
pub struct ImportPaths {
    pub ssh_dir: PathBuf,
    pub ssh_config: PathBuf,
    pub known_hosts: PathBuf,
    pub putty_sessions: PathBuf,
    pub filezilla: PathBuf,
}

impl ImportPaths {
    /// The usual locations under `home`.
    pub fn for_home(home: &Path) -> Self {
        let ssh_dir = home.join(".ssh");
        ImportPaths {
            ssh_config: ssh_dir.join("config"),
            known_hosts: ssh_dir.join("known_hosts"),
            ssh_dir,
            putty_sessions: home.join(".putty").join("sessions"),
            filezilla: home.join(".config").join("filezilla").join("sitemanager.xml"),
        }
    }

    /// The locations for the current user (honors the platform config folder for FileZilla).
    pub fn detect() -> Self {
        let mut p = ImportPaths::for_home(&crate::paths::home_dir());
        if let Some(base) = directories::BaseDirs::new() {
            let name = if cfg!(windows) { "FileZilla" } else { "filezilla" };
            let candidate = base.config_dir().join(name).join("sitemanager.xml");
            if candidate.exists() || !p.filezilla.exists() {
                p.filezilla = candidate;
            }
        }
        p
    }
}

pub fn scan() -> ImportScan {
    scan_with(&ImportPaths::detect())
}

/// [`scan`] over explicit locations.
pub fn scan_with(paths: &ImportPaths) -> ImportScan {
    let mut out = ImportScan::default();
    let path_str = |p: &Path| Some(p.to_string_lossy().into_owned());
    let mut unsupported: Vec<String> = Vec::new();
    let mut add_unsupported = |u: &str| {
        if !unsupported.iter().any(|x| x == u) {
            unsupported.push(u.to_string());
        }
    };

    // ~/.ssh/config
    let mut src = SourceScan { source: "sshConfig".into(), path: path_str(&paths.ssh_config), ..Default::default() };
    if paths.ssh_config.is_file() {
        src.found = true;
        match crate::sshconfig::parse_file_full(&paths.ssh_config) {
            Ok(parsed) => {
                src.count = parsed.hosts.len();
                src.detail = plural(parsed.hosts.len(), "host", "hosts");
                for u in parsed.unsupported.iter().chain(parsed.hosts.iter().flat_map(|h| h.unsupported.iter())) {
                    add_unsupported(u);
                }
                out.ssh_config_hosts = parsed.hosts;
            }
            Err(e) => src.detail = e.to_string(),
        }
    } else {
        src.detail = "Not found".into();
    }
    out.sources.push(src);

    // ~/.ssh/known_hosts
    let mut src = SourceScan { source: "knownHosts".into(), path: path_str(&paths.known_hosts), ..Default::default() };
    match read_limited(&paths.known_hosts) {
        Some(text) => {
            let entries = crate::sshconfig::parse_known_hosts(&text);
            let hashed = entries.iter().filter(|e| e.hashed.is_some()).count();
            src.found = true;
            src.count = entries.len();
            src.detail = if hashed > 0 {
                format!("{}, {hashed} hashed", plural(entries.len(), "entry", "entries"))
            } else {
                plural(entries.len(), "entry", "entries")
            };
        }
        None => src.detail = "Not found".into(),
    }
    out.sources.push(src);

    // Private keys directly inside ~/.ssh
    let mut src = SourceScan { source: "keys".into(), path: path_str(&paths.ssh_dir), ..Default::default() };
    if paths.ssh_dir.is_dir() {
        out.keys = crate::keys::scan_disk(std::slice::from_ref(&paths.ssh_dir), 1, Duration::from_secs(3));
        let encrypted = out.keys.iter().filter(|k| k.encrypted).count();
        src.found = true;
        src.count = out.keys.len();
        src.detail = if encrypted > 0 {
            format!("{}, {encrypted} with a passphrase", plural(out.keys.len(), "key", "keys"))
        } else {
            plural(out.keys.len(), "key", "keys")
        };
    } else {
        src.detail = "Not found".into();
    }
    out.sources.push(src);

    // PuTTY (Linux)
    let mut src = SourceScan { source: "putty".into(), path: path_str(&paths.putty_sessions), ..Default::default() };
    if paths.putty_sessions.is_dir() {
        let hosts = hosts_from_putty_dir(&paths.putty_sessions);
        src.found = true;
        src.count = hosts.len();
        src.detail = plural(hosts.len(), "SSH session", "SSH sessions");
    } else {
        src.detail = "Not found".into();
    }
    out.sources.push(src);

    // FileZilla
    let mut src = SourceScan { source: "filezilla".into(), path: path_str(&paths.filezilla), ..Default::default() };
    match read_limited(&paths.filezilla) {
        Some(text) => {
            src.found = true;
            match hosts_from_filezilla_xml(&text) {
                Ok(hosts) => {
                    src.count = hosts.len();
                    src.detail = plural(hosts.len(), "SFTP site", "SFTP sites");
                }
                Err(e) => src.detail = e.to_string(),
            }
        }
        None => src.detail = "Not found".into(),
    }
    out.sources.push(src);

    out.unsupported_options = unsupported;
    out
}

pub(crate) fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn read_limited(path: &Path) -> Option<String> {
    let bytes = read_file_limited(path, MAX_IMPORT_FILE).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads a regular file of at most `limit` bytes. The size reported on disk can't be
/// trusted (files in /proc report 0 and stream gigabytes), so the read itself is bounded
/// too. The file is opened non-blocking, so a FIFO is refused instead of hanging the
/// import; symlinks are followed, as ssh does.
pub fn read_file_limited(path: &Path, limit: u64) -> crate::Result<Vec<u8>> {
    use std::io::Read;
    let too_large = || invalid(format!("{} is too large (the limit is {} KiB)", path.display(), limit / 1024));
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Only changes how FIFOs and devices open; reads of regular files are unaffected.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = opts.open(path)?;
    // Checked on the open file, so it can't be swapped after the check.
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid(format!("{} is not a regular file", path.display())));
    }
    if meta.len() > limit {
        return Err(too_large());
    }
    // Fixed-size chunks rather than `take(limit + 1)`: some /proc files refuse reads of odd
    // sizes, which would hide "too large" behind an I/O error.
    let mut buf = Vec::with_capacity(meta.len() as usize);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if (buf.len() + n) as u64 > limit {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// `[user@]host[:port]`, `[v6]:port`, with an optional `ssh://` prefix.
pub fn split_target(s: &str) -> (Option<String>, String, Option<u16>) {
    let s = s.trim();
    let s = s.strip_prefix("ssh://").unwrap_or(s);
    let (user, rest) = match s.rsplit_once('@') {
        Some((u, r)) if !u.is_empty() => (Some(u.to_string()), r),
        _ => (None, s),
    };
    if let Some(inner) = rest.strip_prefix('[')
        && let Some((host, after)) = inner.split_once(']')
    {
        let port = after.strip_prefix(':').and_then(|p| p.parse().ok());
        return (user, host.to_string(), port);
    }
    if rest.matches(':').count() == 1
        && let Some((host, port)) = rest.split_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        return (user, host.to_string(), Some(port));
    }
    (user, rest.to_string(), None)
}

fn same_target(h: &Host, address: &str, port: u16, user: &str) -> bool {
    h.address.eq_ignore_ascii_case(address) && h.port == port && h.user == user
}

/// Turns ssh_config entries into hosts. ProxyJump aliases become jump_chain ids of the
/// created hosts (or of `existing` hosts with the same alias/label). Skips entries that
/// match an existing host (same address, port and user).
pub fn hosts_from_ssh_config(entries: &[SshConfigHost], existing: &[Host]) -> Vec<Host> {
    let now = now_ms();
    let mut out: Vec<Host> = Vec::new();
    // lowercase alias -> id of the host it became (or the host it duplicates)
    let mut alias_ids: HashMap<String, String> = HashMap::new();
    // (entry index, index in `out`)
    let mut created: Vec<(usize, usize)> = Vec::new();

    for (ei, e) in entries.iter().enumerate().take(MAX_RECORDS) {
        let address = e.hostname.trim();
        if address.is_empty() {
            continue;
        }
        let user = e.user.clone().unwrap_or_default();
        let port = e.port.unwrap_or(22);
        if let Some(dup) = existing.iter().chain(out.iter()).find(|h| same_target(h, address, port, &user)) {
            alias_ids.entry(e.alias.to_lowercase()).or_insert_with(|| dup.id.clone());
            continue;
        }
        let mut notes: Vec<String> = e.identity_files.iter().map(|f| format!("IdentityFile: {f}")).collect();
        if e.identities_only == Some(true) {
            // Honoured once the key above is linked: then only agent keys matching it are
            // offered. Without it every agent key would be tried.
            notes.push("IdentitiesOnly: yes (import the key above so only it is offered)".into());
        }
        notes.extend(e.unsupported.iter().map(|u| format!("Not imported: {u}")));
        let mut host = Host {
            id: new_id(),
            label: e.alias.clone(),
            address: address.to_string(),
            port,
            user,
            notes: notes.join("\n"),
            agent_forwarding: e.forward_agent.unwrap_or(false),
            created_at: now,
            updated_at: now,
            ..Default::default()
        };
        if e.proxy_command {
            archive_unroutable(&mut host, "it connects through a ProxyCommand, which Watermelon doesn't run");
        } else if e.proxy_in_match {
            archive_unroutable(&mut host, "a Match block of the config may send it through a proxy, and Match blocks aren't imported");
        }
        alias_ids.insert(e.alias.to_lowercase(), host.id.clone());
        created.push((ei, out.len()));
        out.push(host);
    }

    for (ei, oi) in created {
        let e = &entries[ei];
        if e.proxy_jump.is_empty() {
            continue;
        }
        let own_id = out[oi].id.clone();
        let resolved: Vec<Option<String>> =
            e.proxy_jump.iter().map(|hop| resolve_jump(hop, &alias_ids, existing, &out).filter(|id| *id != own_id)).collect();
        if resolved.iter().all(Option::is_some) {
            out[oi].jump_chain = resolved.into_iter().flatten().collect();
        } else {
            let host = &mut out[oi];
            push_note(host, &format!("ProxyJump: {} (jump host not found, set it up manually)", e.proxy_jump.join(",")));
            archive_unroutable(host, "its jump host wasn't found");
        }
    }
    out
}

fn push_note(h: &mut Host, line: &str) {
    if !h.notes.is_empty() {
        h.notes.push('\n');
    }
    h.notes.push_str(line);
}

/// A host whose original reaches the server through a proxy or jump host that couldn't be
/// imported is archived with a note: used as it is, it would connect directly, skipping
/// the proxy, and possibly reach another machine that answers to the same name.
/// True when the host wasn't archived before (the import archived it).
pub fn archive_unroutable(h: &mut Host, why: &str) -> bool {
    let newly = !h.archived;
    h.archived = true;
    push_note(h, &format!("Archived on import: {why}. Set a jump host, then unarchive it."));
    newly
}

fn resolve_jump(hop: &str, alias_ids: &HashMap<String, String>, existing: &[Host], created: &[Host]) -> Option<String> {
    let hop = hop.trim();
    if let Some(id) = alias_ids.get(&hop.to_lowercase()) {
        return Some(id.clone());
    }
    if let Some(h) = existing.iter().find(|h| h.label.eq_ignore_ascii_case(hop)) {
        return Some(h.id.clone());
    }
    let (user, host, port) = split_target(hop);
    if let Some(id) = alias_ids.get(&host.to_lowercase())
        && user.is_none()
        && port.is_none()
    {
        return Some(id.clone());
    }
    let port = port.unwrap_or(22);
    existing
        .iter()
        .chain(created.iter())
        .find(|h| h.address.eq_ignore_ascii_case(&host) && h.port == port && user.as_ref().is_none_or(|u| *u == h.user))
        .or_else(|| {
            // A hop like "user@alias" that names a config alias.
            let id = alias_ids.get(&host.to_lowercase())?;
            existing.iter().chain(created.iter()).find(|h| h.id == *id && user.as_ref().is_none_or(|u| *u == h.user))
        })
        .map(|h| h.id.clone())
}

/// Tunnels for the forwards of ssh_config entries, attached to the hosts (matched by
/// label = alias) that `hosts_from_ssh_config` produced or that already exist.
pub fn tunnels_from_ssh_config(entries: &[SshConfigHost], hosts: &[Host]) -> Vec<Tunnel> {
    let now = now_ms();
    let mut out = Vec::new();
    for e in entries {
        let Some(host) = hosts.iter().find(|h| h.label.eq_ignore_ascii_case(&e.alias)) else { continue };
        let kinds = [
            (TunnelKind::Local, &e.local_forwards, "L"),
            (TunnelKind::Remote, &e.remote_forwards, "R"),
            (TunnelKind::Dynamic, &e.dynamic_forwards, "D"),
        ];
        for (kind, specs, letter) in kinds {
            for f in specs {
                out.push(Tunnel {
                    id: new_id(),
                    name: format!("{} {letter}{}", e.alias, f.bind_port),
                    host_id: host.id.clone(),
                    kind,
                    bind_address: f.bind_address.clone(),
                    bind_port: f.bind_port,
                    dest_host: f.dest_host.clone(),
                    dest_port: f.dest_port,
                    auto_start: false,
                    updated_at: now,
                });
            }
        }
    }
    out
}

// ----------------------------------------------------------------- PuTTY

/// ~/.putty/sessions (Linux PuTTY) -> hosts.
pub fn hosts_from_putty() -> Vec<Host> {
    hosts_from_putty_dir(&ImportPaths::detect().putty_sessions)
}

/// Every SSH session file in `dir`.
pub fn hosts_from_putty_dir(dir: &Path) -> Vec<Host> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries.flatten().filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false)).map(|e| e.path()).collect();
    files.sort();
    files
        .iter()
        .take(MAX_RECORDS)
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let text = read_limited(p)?;
            parse_putty_session(&percent_decode(&name), &text)
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One PuTTY session file ("Key=Value" lines). None for non-SSH sessions and defaults.
pub fn parse_putty_session(name: &str, text: &str) -> Option<Host> {
    if name.eq_ignore_ascii_case("Default Settings") {
        return None;
    }
    let mut kv: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.entry(k.trim()).or_insert(v.trim());
        }
    }
    let protocol = kv.get("Protocol").copied().unwrap_or("ssh");
    if !protocol.eq_ignore_ascii_case("ssh") {
        return None;
    }
    let (user_in_host, address, _) = split_target(kv.get("HostName").copied().unwrap_or(""));
    if address.is_empty() {
        return None;
    }
    let port = kv.get("PortNumber").and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0).unwrap_or(22);
    let user = kv.get("UserName").map(|s| s.to_string()).filter(|s| !s.is_empty()).or(user_in_host).unwrap_or_default();
    let mut notes = Vec::new();
    if let Some(key) = kv.get("PublicKeyFile").filter(|k| !k.is_empty()) {
        notes.push(format!("IdentityFile: {key}"));
    }
    if kv.get("PortForwardings").is_some_and(|f| !f.is_empty()) {
        notes.push("Not imported: PuTTY port forwardings".to_string());
    }
    let proxied = kv.get("ProxyMethod").is_some_and(|m| *m != "0");
    if proxied {
        notes.push("Not imported: PuTTY proxy settings".to_string());
    }
    let now = now_ms();
    let mut host = Host {
        id: new_id(),
        label: name.to_string(),
        address,
        port,
        user,
        notes: notes.join("\n"),
        agent_forwarding: kv.get("AgentFwd").is_some_and(|v| *v == "1"),
        compression: kv.get("Compression").is_some_and(|v| *v == "1"),
        created_at: now,
        updated_at: now,
        ..Default::default()
    };
    if proxied {
        archive_unroutable(&mut host, "it connects through a proxy, which wasn't imported");
    }
    Some(host)
}

// ----------------------------------------------------------------- FileZilla

/// ~/.config/filezilla/sitemanager.xml SFTP sites -> hosts (passwords are never imported).
pub fn hosts_from_filezilla() -> Vec<Host> {
    read_limited(&ImportPaths::detect().filezilla).and_then(|t| hosts_from_filezilla_xml(&t).ok()).unwrap_or_default()
}

/// SFTP sites of a FileZilla site manager file. The innermost folder becomes a tag.
pub fn hosts_from_filezilla_xml(text: &str) -> crate::Result<Vec<Host>> {
    let root = xml::parse(text)?;
    let mut out = Vec::new();
    let servers = root.find_path(&["FileZilla3", "Servers"]).ok_or_else(|| invalid("not a FileZilla site manager file"))?;
    collect_filezilla(servers, None, &mut out);
    Ok(out)
}

fn collect_filezilla(node: &xml::Element, folder: Option<&str>, out: &mut Vec<Host>) {
    for child in node.elements() {
        if out.len() >= MAX_RECORDS {
            return;
        }
        match child.name.as_str() {
            "Folder" => {
                let name = child.own_text();
                let name = name.trim();
                collect_filezilla(child, if name.is_empty() { folder } else { Some(name) }, out);
            }
            "Server" => {
                // 1 = SFTP. FTP/FTPS sites are not SSH hosts.
                if child.child_text("Protocol").trim() != "1" {
                    continue;
                }
                let address = child.child_text("Host").trim().to_string();
                if address.is_empty() {
                    continue;
                }
                let port = child.child_text("Port").trim().parse::<u16>().ok().filter(|p| *p > 0).unwrap_or(22);
                let name = child.child_text("Name").trim().to_string();
                let mut notes = Vec::new();
                let keyfile = child.child_text("Keyfile");
                if !keyfile.trim().is_empty() {
                    notes.push(format!("IdentityFile: {}", keyfile.trim()));
                }
                let comments = child.child_text("Comments");
                if !comments.trim().is_empty() {
                    notes.push(comments.trim().to_string());
                }
                let now = now_ms();
                out.push(Host {
                    id: new_id(),
                    label: if name.is_empty() { address.clone() } else { name },
                    address,
                    port,
                    user: child.child_text("User").trim().to_string(),
                    tags: folder.map(|f| vec![f.to_string()]).unwrap_or_default(),
                    notes: notes.join("\n"),
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                });
            }
            _ => {}
        }
    }
}

/// A small XML reader for configuration files: elements, text, entities, comments,
/// CDATA. No DTDs, no external entities.
mod xml {
    use crate::error::invalid;

    const MAX_DEPTH: usize = 64;

    #[derive(Debug, Default)]
    pub struct Element {
        pub name: String,
        pub children: Vec<Node>,
    }

    #[derive(Debug)]
    pub enum Node {
        Element(Element),
        Text(String),
    }

    impl Element {
        pub fn elements(&self) -> impl Iterator<Item = &Element> {
            self.children.iter().filter_map(|c| match c {
                Node::Element(e) => Some(e),
                Node::Text(_) => None,
            })
        }

        /// Text directly inside this element (not inside children).
        pub fn own_text(&self) -> String {
            self.children
                .iter()
                .filter_map(|c| match c {
                    Node::Text(t) => Some(t.as_str()),
                    Node::Element(_) => None,
                })
                .collect()
        }

        pub fn child_text(&self, name: &str) -> String {
            self.elements().find(|e| e.name == name).map(|e| e.own_text()).unwrap_or_default()
        }

        pub fn find_path(&self, path: &[&str]) -> Option<&Element> {
            let mut cur = self;
            for p in path {
                cur = cur.elements().find(|e| e.name == *p)?;
            }
            Some(cur)
        }
    }

    /// Parses a document into a synthetic root element holding the top-level elements.
    pub fn parse(text: &str) -> crate::Result<Element> {
        let mut stack: Vec<Element> = vec![Element::default()];
        let mut rest = text.trim_start_matches('\u{feff}');
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("<!--") {
                let end = after.find("-->").ok_or_else(|| invalid("unterminated XML comment"))?;
                rest = &after[end + 3..];
            } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after.find("]]>").ok_or_else(|| invalid("unterminated CDATA"))?;
                push_text(&mut stack, after[..end].to_string());
                rest = &after[end + 3..];
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                let end = rest.find('>').ok_or_else(|| invalid("malformed XML"))?;
                rest = &rest[end + 1..];
            } else if let Some(after) = rest.strip_prefix("</") {
                let end = after.find('>').ok_or_else(|| invalid("malformed XML"))?;
                let name = after[..end].trim();
                if stack.len() < 2 || stack.last().map(|e| e.name.as_str()) != Some(name) {
                    return Err(invalid("mismatched XML tags"));
                }
                let done = stack.pop().expect("checked above");
                stack.last_mut().expect("root").children.push(Node::Element(done));
                rest = &after[end + 1..];
            } else if let Some(after) = rest.strip_prefix('<') {
                let end = tag_end(after).ok_or_else(|| invalid("malformed XML"))?;
                let inner = &after[..end];
                let self_closing = inner.ends_with('/');
                let inner = inner.trim_end_matches('/');
                let name: String = inner.split(|c: char| c.is_whitespace()).next().unwrap_or("").to_string();
                if name.is_empty() {
                    return Err(invalid("malformed XML"));
                }
                let el = Element { name, children: Vec::new() };
                if self_closing {
                    stack.last_mut().expect("root").children.push(Node::Element(el));
                } else {
                    if stack.len() > MAX_DEPTH {
                        return Err(invalid("XML nested too deeply"));
                    }
                    stack.push(el);
                }
                rest = &after[end + 1..];
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                push_text(&mut stack, decode_entities(&rest[..end]));
                rest = &rest[end..];
            }
        }
        if stack.len() != 1 {
            return Err(invalid("unterminated XML element"));
        }
        Ok(stack.pop().expect("root"))
    }

    /// Index of the `>` that closes a tag, skipping quoted attribute values.
    fn tag_end(s: &str) -> Option<usize> {
        let mut quote: Option<char> = None;
        for (i, c) in s.char_indices() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == '>' => return Some(i),
                None => {}
            }
        }
        None
    }

    fn push_text(stack: &mut [Element], text: String) {
        if text.is_empty() {
            return;
        }
        if let Some(top) = stack.last_mut() {
            top.children.push(Node::Text(text));
        }
    }

    pub fn decode_entities(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let Some(end) = after.find(';').filter(|e| *e <= 10) else {
                out.push('&');
                rest = after;
                continue;
            };
            let ent = &after[..end];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => ent
                    .strip_prefix("#x")
                    .or_else(|| ent.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            };
            match decoded {
                Some(c) => {
                    out.push(c);
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

// ----------------------------------------------------------------- CSV

/// RFC 4180 records. The delimiter is `,` unless the header only has `;`.
fn parse_csv(text: &str) -> crate::Result<Vec<Vec<String>>> {
    let text = text.trim_start_matches('\u{feff}');
    let header_line = text.lines().next().unwrap_or("");
    let delim = if !header_line.contains(',') && header_line.contains(';') { ';' } else { ',' };
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => in_quotes = true,
            c if c == delim => {
                row.push(std::mem::take(&mut field));
                any = true;
            }
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                any = false;
                if rows.len() > MAX_RECORDS + 1 {
                    return Err(invalid("too many rows"));
                }
            }
            c => {
                field.push(c);
                any = true;
            }
        }
    }
    if in_quotes {
        return Err(invalid("unterminated quote in CSV"));
    }
    if any || !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// CSV with a header row; columns: label,address,port,user,tags,notes (any order, extras ignored).
/// Common synonyms are accepted (name, host, hostname, username, comment...). Tags are
/// separated by `;`, `|` or `,`. An address like `user@host:port` fills empty columns.
pub fn hosts_from_csv(text: &str) -> crate::Result<Vec<Host>> {
    if text.len() as u64 > MAX_IMPORT_FILE {
        return Err(invalid("the file is too large"));
    }
    let rows = parse_csv(text)?;
    let Some((header, body)) = rows.split_first() else { return Err(invalid("the CSV file is empty")) };
    let col = |names: &[&str]| header.iter().position(|h| names.contains(&h.trim().to_ascii_lowercase().as_str()));
    let c_label = col(&["label", "name", "alias", "title"]);
    let c_addr = col(&["address", "host", "hostname", "ip", "server"]).ok_or_else(|| invalid("the CSV needs an address column"))?;
    let c_port = col(&["port"]);
    let c_user = col(&["user", "username", "login"]);
    let c_tags = col(&["tags", "tag", "groups"]);
    let c_notes = col(&["notes", "note", "comment", "comments", "description"]);
    let get = |row: &[String], c: Option<usize>| c.and_then(|i| row.get(i)).map(|s| unescape_cell(s.trim()).trim().to_string()).unwrap_or_default();
    let now = now_ms();
    let mut out = Vec::new();
    for (i, row) in body.iter().enumerate() {
        let line = i + 2;
        let raw_addr = get(row, Some(c_addr));
        if raw_addr.is_empty() {
            continue;
        }
        let (addr_user, address, addr_port) = split_target(&raw_addr);
        let port_text = get(row, c_port);
        let port = if port_text.is_empty() {
            addr_port.unwrap_or(22)
        } else {
            port_text.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| invalid(format!("row {line}: invalid port {port_text:?}")))?
        };
        let user = Some(get(row, c_user)).filter(|u| !u.is_empty()).or(addr_user).unwrap_or_default();
        let label = Some(get(row, c_label)).filter(|l| !l.is_empty()).unwrap_or_else(|| address.clone());
        let tags: Vec<String> = get(row, c_tags).split([';', '|', ',']).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect();
        out.push(Host {
            id: new_id(),
            label,
            address,
            port,
            user,
            tags,
            notes: get(row, c_notes),
            created_at: now,
            updated_at: now,
            ..Default::default()
        });
    }
    Ok(out)
}

/// A cell starting with one of these runs as a formula when the file is opened in a
/// spreadsheet (`=HYPERLINK(…)`, `=cmd|…`, `@SUM(…)`).
const FORMULA_START: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// One CSV cell. A leading `'` makes spreadsheets show a formula-like value as text (the
/// usual defence against CSV injection), and the cell is quoted per RFC 4180 when it holds
/// a delimiter (`;` too, which some locales use), a quote, a line break or edge spaces.
fn csv_cell(s: &str) -> String {
    let s = if s.starts_with(FORMULA_START) { format!("'{s}") } else { s.to_string() };
    if s.contains([',', ';', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// Undoes the `'` that [`csv_cell`] adds, so an export imports back unchanged.
fn unescape_cell(s: &str) -> &str {
    match s.strip_prefix('\'') {
        Some(rest) if rest.starts_with(FORMULA_START) => rest,
        _ => s,
    }
}

/// The hosts as CSV with the columns [`hosts_from_csv`] reads, leaving out what
/// [`export_hosts_json`] leaves out (the CSV has no keys or environment variables at all).
pub fn export_hosts_csv(library: &Library) -> String {
    let mut out = String::from("label,address,port,user,tags,notes\r\n");
    for h in &library.hosts {
        let cells = [h.label.clone(), h.address.clone(), h.port.to_string(), h.user.clone(), h.tags.join(";"), strip_key_paths(&h.notes)];
        out.push_str(&cells.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

// ----------------------------------------------------------------- JSON

const JSON_FORMAT: &str = "watermelon-hosts";
const JSON_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct HostsExport {
    format: String,
    version: u32,
    #[serde(default)]
    folders: Vec<Folder>,
    #[serde(default)]
    hosts: Vec<Host>,
}

/// Notes without the key paths an import put there.
fn strip_key_paths(notes: &str) -> String {
    notes.lines().filter(|l| !l.trim_start().starts_with("IdentityFile:")).collect::<Vec<_>>().join("\n")
}

/// Shareable JSON (folders + hosts, no secrets, no key material).
/// Left out: key and identity references, key paths in notes, environment variables
/// (they often carry tokens) and usage times.
pub fn export_hosts_json(library: &Library) -> String {
    let folders = library
        .folders
        .iter()
        .map(|f| {
            let mut f = f.clone();
            f.defaults.identity_id = None;
            f
        })
        .collect();
    let hosts = library
        .hosts
        .iter()
        .map(|h| {
            let mut h = h.clone();
            h.auth.identity_id = None;
            h.auth.key_id = None;
            h.env_vars.clear();
            h.notes = strip_key_paths(&h.notes);
            h.last_used = None;
            h
        })
        .collect();
    let doc = HostsExport { format: JSON_FORMAT.into(), version: JSON_VERSION, folders, hosts };
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

/// Reads an export made by [`export_hosts_json`]. Every folder and host gets a new id
/// (references between them are remapped), so importing twice never collides.
pub fn import_hosts_json(text: &str) -> crate::Result<(Vec<Folder>, Vec<Host>)> {
    if text.len() as u64 > MAX_IMPORT_FILE {
        return Err(invalid("the file is too large"));
    }
    let doc: HostsExport = serde_json::from_str(text).map_err(|e| invalid(format!("not a Watermelon hosts file: {e}")))?;
    if doc.format != JSON_FORMAT {
        return Err(invalid("not a Watermelon hosts file"));
    }
    if doc.version == 0 || doc.version > JSON_VERSION {
        return Err(invalid(format!("unsupported hosts file version {}", doc.version)));
    }
    if doc.folders.len() > MAX_RECORDS || doc.hosts.len() > MAX_RECORDS {
        return Err(invalid("too many records"));
    }
    let now = now_ms();
    let hosts_in: Vec<Host> = doc.hosts.into_iter().filter(|h| !h.address.trim().is_empty()).collect();
    let host_ids: HashMap<String, String> = hosts_in.iter().filter(|h| !h.id.is_empty()).map(|h| (h.id.clone(), new_id())).collect();
    // A jump host that isn't in the file gets an id nothing has, never one that could name a
    // host of this vault: the import then archives what would otherwise connect directly.
    let remap_chain = |chain: &[String]| -> Vec<String> { chain.iter().map(|j| host_ids.get(j).cloned().unwrap_or_else(new_id)).collect() };
    let folder_ids: HashMap<String, String> = doc.folders.iter().map(|f| (f.id.clone(), new_id())).collect();
    let mut folders: Vec<Folder> = doc
        .folders
        .into_iter()
        .map(|mut f| {
            f.id = folder_ids[&f.id].clone();
            f.parent_id = f.parent_id.as_ref().and_then(|p| folder_ids.get(p).cloned());
            f.defaults.identity_id = None;
            f.defaults.jump_chain = f.defaults.jump_chain.as_deref().map(remap_chain);
            f.updated_at = now;
            f
        })
        .collect();
    break_folder_cycles(&mut folders);

    let hosts = hosts_in
        .into_iter()
        .map(|mut h| {
            h.id = host_ids.get(&h.id).cloned().unwrap_or_else(new_id);
            h.folder_id = h.folder_id.as_ref().and_then(|f| folder_ids.get(f).cloned());
            h.auth.identity_id = None;
            h.auth.key_id = None;
            h.jump_chain = remap_chain(&h.jump_chain);
            if h.port == 0 {
                h.port = 22;
            }
            if h.label.trim().is_empty() {
                h.label = h.address.clone();
            }
            h.last_used = None;
            h.created_at = now;
            h.updated_at = now;
            h
        })
        .collect();
    Ok((folders, hosts))
}

pub(crate) fn break_folder_cycles(folders: &mut [Folder]) {
    let parents: HashMap<String, Option<String>> = folders.iter().map(|f| (f.id.clone(), f.parent_id.clone())).collect();
    for f in folders.iter_mut() {
        let mut seen = HashSet::new();
        seen.insert(f.id.clone());
        let mut cur = f.parent_id.clone();
        while let Some(p) = cur {
            if !seen.insert(p.clone()) {
                f.parent_id = None;
                break;
            }
            cur = parents.get(&p).cloned().flatten();
        }
    }
}

// ----------------------------------------------------------------- known_hosts

/// Reads ~/.ssh/known_hosts (plain entries only; hashed ones can't be listed) as KnownHost
/// records with source "known_hosts".
pub fn known_hosts_from_file(path: &std::path::Path) -> Vec<KnownHost> {
    let Some(text) = read_limited(path) else { return Vec::new() };
    let added_at = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or_else(now_ms);
    let mut out: Vec<KnownHost> = Vec::new();
    let mut seen = HashSet::new();
    let entries = crate::sshconfig::parse_known_hosts(&text);
    // A key marked @revoked anywhere in the file (hashed lines too) is never trusted, even
    // when a plain line also lists it.
    let revoked: HashSet<Vec<u8>> = entries.iter().filter(|e| e.marker.as_deref() == Some("@revoked")).filter_map(|e| crate::crypto::unb64(&e.key_b64).ok()).collect();
    for entry in entries {
        if entry.hashed.is_some() || entry.marker.is_some() {
            continue;
        }
        let Ok(blob) = crate::crypto::unb64(&entry.key_b64) else { continue };
        if revoked.contains(&blob) {
            continue;
        }
        let fingerprint = crate::keys::fingerprint_of_blob(&blob);
        for pattern in &entry.patterns {
            if pattern.starts_with('!') || pattern.contains(['*', '?']) {
                continue;
            }
            let (host, port) = match pattern.strip_prefix('[').and_then(|r| r.split_once("]:")) {
                Some((h, p)) => match p.parse::<u16>() {
                    Ok(p) => (h.to_string(), p),
                    Err(_) => continue,
                },
                None => (pattern.clone(), 22),
            };
            let host = host.to_lowercase();
            if host.is_empty() || !seen.insert((host.clone(), port, entry.algorithm.clone())) {
                continue;
            }
            out.push(KnownHost {
                host,
                port,
                algorithm: entry.algorithm.clone(),
                fingerprint: fingerprint.clone(),
                public_key: entry.key_b64.clone(),
                added_at,
                source: "known_hosts".into(),
            });
            if out.len() >= MAX_RECORDS {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sshconfig::parse_str;

    fn existing(label: &str, address: &str, port: u16, user: &str) -> Host {
        Host { id: new_id(), label: label.into(), address: address.into(), port, user: user.into(), ..Default::default() }
    }

    #[test]
    fn ssh_config_to_hosts_with_jumps_and_duplicates() {
        let cfg = "\
Host bastion
  HostName bastion.example.com
  User jump
Host app
  HostName 10.0.0.10
  User deploy
  ProxyJump bastion
  IdentityFile /keys/app
  LocalCommand echo hi
Host deep
  HostName 10.0.0.11
  ProxyJump bastion,app
Host via-existing
  HostName 10.0.0.12
  ProxyJump old-gw
Host via-address
  HostName 10.0.0.13
  ProxyJump jump@bastion.example.com:22
Host broken
  HostName 10.0.0.14
  ProxyJump nowhere
Host dup
  HostName known.example.com
  Port 2222
  User me
Host via-dup
  HostName 10.0.0.15
  ProxyJump dup
";
        let entries = parse_str(cfg, Path::new("/"));
        let old_gw = existing("old-gw", "gw.example.com", 22, "root");
        let known = existing("Known", "known.example.com", 2222, "me");
        let hosts = hosts_from_ssh_config(&entries, &[old_gw.clone(), known.clone()]);
        let get = |label: &str| hosts.iter().find(|h| h.label == label).unwrap_or_else(|| panic!("{label}"));
        assert!(hosts.iter().all(|h| h.label != "dup"), "duplicates of existing hosts are skipped");
        let bastion = get("bastion");
        let app = get("app");
        assert_eq!(app.user, "deploy");
        assert_eq!(app.jump_chain, vec![bastion.id.clone()]);
        assert!(app.notes.contains("IdentityFile: /keys/app"));
        assert!(app.notes.contains("Not imported: LocalCommand"));
        assert_eq!(get("deep").jump_chain, vec![bastion.id.clone(), app.id.clone()]);
        assert_eq!(get("via-existing").jump_chain, vec![old_gw.id.clone()]);
        assert_eq!(get("via-address").jump_chain, vec![bastion.id.clone()]);
        let broken = get("broken");
        assert!(broken.jump_chain.is_empty());
        assert!(broken.notes.contains("ProxyJump: nowhere"));
        assert_eq!(get("via-dup").jump_chain, vec![known.id.clone()]);
        assert!(hosts.iter().all(|h| h.folder_id.is_none() && h.port == 22));
        // Importing the result again skips everything.
        assert!(hosts_from_ssh_config(&entries, &[hosts.clone(), vec![old_gw, known]].concat()).is_empty());
    }

    #[test]
    fn tunnels_follow_forwards() {
        let entries = parse_str("Host t\n  HostName t.example\n  LocalForward 8080 db:5432\n  DynamicForward 1080\n", Path::new("/"));
        let hosts = hosts_from_ssh_config(&entries, &[]);
        let tunnels = tunnels_from_ssh_config(&entries, &hosts);
        assert_eq!(tunnels.len(), 2);
        assert_eq!(tunnels[0].kind, TunnelKind::Local);
        assert_eq!((tunnels[0].bind_port, tunnels[0].dest_host.as_str(), tunnels[0].dest_port), (8080, "db", 5432));
        assert_eq!(tunnels[1].kind, TunnelKind::Dynamic);
        assert!(tunnels.iter().all(|t| t.host_id == hosts[0].id));
    }

    #[test]
    fn putty_sessions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("My%20Server"),
            "Present=1\nHostName=admin@srv.example.com\nPortNumber=2022\nProtocol=ssh\nUserName=\nPublicKeyFile=/home/me/key.ppk\nAgentFwd=1\nPortForwardings=L8080=localhost:80\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("Default%20Settings"), "HostName=x\nProtocol=ssh\n").unwrap();
        std::fs::write(dir.path().join("telnet-box"), "HostName=old.example\nProtocol=telnet\n").unwrap();
        std::fs::write(dir.path().join("empty"), "Protocol=ssh\nHostName=\n").unwrap();
        let hosts = hosts_from_putty_dir(dir.path());
        assert_eq!(hosts.len(), 1);
        let h = &hosts[0];
        assert_eq!(h.label, "My Server");
        assert_eq!((h.address.as_str(), h.port, h.user.as_str()), ("srv.example.com", 2022, "admin"));
        assert!(h.agent_forwarding);
        assert!(h.notes.contains("IdentityFile: /home/me/key.ppk"));
        assert!(h.notes.contains("port forwardings"));
    }

    const FILEZILLA: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
<FileZilla3 version="3.66.0" platform="*nix">
  <!-- a comment with <Server> inside -->
  <Servers>
    <Server>
      <Host>sftp.example.com</Host>
      <Port>2222</Port>
      <Protocol>1</Protocol>
      <Type>0</Type>
      <User>alice</User>
      <Pass encoding="base64">c2VjcmV0</Pass>
      <Logontype>1</Logontype>
      <Name>Tom &amp; Jerry&#39;s &lt;box&gt;</Name>
      <Comments><![CDATA[uses <cdata>]]></Comments>
      <Keyfile>/home/alice/.ssh/id_ed25519</Keyfile>
    </Server>
    <Folder expanded="1">Work
      <Server>
        <Host>ftp.example.com</Host>
        <Port>21</Port>
        <Protocol>0</Protocol>
        <User>bob</User>
        <Name>plain ftp</Name>
      </Server>
      <Folder>Nested
        <Server>
          <Host>deep.example.com</Host>
          <Protocol>1</Protocol>
          <User>carol</User>
          <Name attr="a > b">Deep</Name>
          <Empty/>
        </Server>
      </Folder>
    </Folder>
  </Servers>
</FileZilla3>
"#;

    #[test]
    fn filezilla_sites() {
        let hosts = hosts_from_filezilla_xml(FILEZILLA).unwrap();
        assert_eq!(hosts.len(), 2);
        let a = &hosts[0];
        assert_eq!(a.label, "Tom & Jerry's <box>");
        assert_eq!((a.address.as_str(), a.port, a.user.as_str()), ("sftp.example.com", 2222, "alice"));
        assert!(a.notes.contains("IdentityFile: /home/alice/.ssh/id_ed25519"));
        assert!(a.notes.contains("uses <cdata>"));
        assert!(!format!("{hosts:?}").contains("c2VjcmV0") && !format!("{hosts:?}").contains("secret"), "passwords are never imported");
        let d = &hosts[1];
        assert_eq!((d.label.as_str(), d.port), ("Deep", 22));
        assert_eq!(d.tags, vec!["Nested"]);
        assert!(hosts_from_filezilla_xml("<FileZilla3><Servers><Server></FileZilla3>").is_err());
        assert!(hosts_from_filezilla_xml("<other/>").is_err());
    }

    #[test]
    fn csv_import() {
        let csv = "\u{feff}Name,Host,Port,Username,Tags,Notes,Extra\r\n\
web,web.example.com,22,root,prod;web,\"multi\nline, with comma\",x\r\n\
,10.0.0.1,,,,,\r\n\
db,deploy@db.example.com:2200,,,\"a, b\",\"say \"\"hi\"\"\",\r\n\
\r\n\
,,,,,,\r\n";
        let hosts = hosts_from_csv(csv).unwrap();
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].label, "web");
        assert_eq!(hosts[0].tags, vec!["prod", "web"]);
        assert_eq!(hosts[0].notes, "multi\nline, with comma");
        assert_eq!((hosts[1].label.as_str(), hosts[1].port, hosts[1].user.as_str()), ("10.0.0.1", 22, ""));
        assert_eq!((hosts[2].address.as_str(), hosts[2].port, hosts[2].user.as_str()), ("db.example.com", 2200, "deploy"));
        assert_eq!(hosts[2].tags, vec!["a", "b"]);
        assert_eq!(hosts[2].notes, "say \"hi\"");

        let semi = "label;address;port\nx;x.example;2022\n";
        assert_eq!(hosts_from_csv(semi).unwrap()[0].port, 2022);
        assert!(hosts_from_csv("label,port\nx,22\n").is_err(), "address column is required");
        let err = hosts_from_csv("address,port\nh,99999\n").unwrap_err();
        assert!(err.to_string().contains("row 2"), "{err}");
        assert!(hosts_from_csv("address\n\"unterminated\n").is_err());
        assert!(hosts_from_csv("").is_err());
    }

    #[test]
    fn json_roundtrip_without_secrets() {
        let folder = Folder { id: "f1".into(), name: "Prod".into(), ..Default::default() };
        let mut sub = Folder { id: "f2".into(), name: "DB".into(), parent_id: Some("f1".into()), ..Default::default() };
        sub.defaults.identity_id = Some("identity-1".into());
        let mut jump = existing("jump", "jump.example", 22, "j");
        jump.folder_id = Some("f1".into());
        let mut db = existing("db", "db.example", 5432, "pg");
        db.folder_id = Some("f2".into());
        db.jump_chain = vec![jump.id.clone()];
        db.auth.key_id = Some("key-1".into());
        db.auth.identity_id = Some("identity-1".into());
        db.env_vars = vec![crate::model::EnvVar { name: "TOKEN".into(), value: "hunter2".into() }];
        db.notes = "IdentityFile: /home/me/.ssh/id_db\nprimary database".into();
        db.color = Some("#ff0000".into());
        let library = Library {
            hosts: vec![jump.clone(), db.clone()],
            folders: vec![folder, sub],
            identities: vec![],
            saved_passwords: vec![format!("host:{}", db.id)],
        };
        let json = export_hosts_json(&library);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["format"], "watermelon-hosts");
        assert_eq!(v["version"], 1);
        for secret in ["hunter2", "TOKEN", "key-1", "identity-1", "/home/me/.ssh/id_db", "savedPasswords"] {
            assert!(!json.contains(secret), "{secret} leaked: {json}");
        }

        let (folders, hosts) = import_hosts_json(&json).unwrap();
        assert_eq!(folders.len(), 2);
        assert_eq!(hosts.len(), 2);
        let f1 = folders.iter().find(|f| f.name == "Prod").unwrap();
        let f2 = folders.iter().find(|f| f.name == "DB").unwrap();
        assert_ne!(f1.id, "f1", "ids are fresh");
        assert_eq!(f2.parent_id.as_deref(), Some(f1.id.as_str()));
        let j = hosts.iter().find(|h| h.label == "jump").unwrap();
        let d = hosts.iter().find(|h| h.label == "db").unwrap();
        assert_ne!(d.id, db.id);
        assert_eq!(d.folder_id.as_deref(), Some(f2.id.as_str()));
        assert_eq!(d.jump_chain, vec![j.id.clone()]);
        assert_eq!(d.port, 5432);
        assert_eq!(d.color.as_deref(), Some("#ff0000"));
        assert_eq!(d.notes, "primary database");
        assert!(d.auth.key_id.is_none());

        assert!(import_hosts_json(r#"{"format":"other","version":1}"#).is_err());
        assert!(import_hosts_json(r#"{"format":"watermelon-hosts","version":2}"#).is_err());
        assert!(import_hosts_json("not json").is_err());
        let cyclic = r#"{"format":"watermelon-hosts","version":1,"folders":[{"id":"a","name":"A","parentId":"b"},{"id":"b","name":"B","parentId":"a"}],"hosts":[{"id":"h","address":"x","jumpChain":["missing"]}]}"#;
        let (folders, hosts) = import_hosts_json(cyclic).unwrap();
        assert!(folders.iter().any(|f| f.parent_id.is_none()), "cycles are broken");
        // A jump host missing from the file becomes an id nothing has (the import archives it).
        assert_eq!(hosts[0].jump_chain.len(), 1);
        assert!(hosts[0].jump_chain[0] != "missing" && hosts[0].jump_chain[0] != hosts[0].id);
        assert_eq!(hosts[0].label, "x");
        assert_eq!(hosts[0].port, 22);
    }

    #[test]
    fn folder_jump_hosts_are_remapped() {
        let json = r#"{"format":"watermelon-hosts","version":1,
          "folders":[{"id":"prod","name":"Prod","defaults":{"jumpChain":["bastion"]}},{"id":"far","name":"Far","defaults":{"jumpChain":["elsewhere"]}}],
          "hosts":[{"id":"bastion","address":"bastion.example"},{"id":"web","address":"web.example","folderId":"prod"}]}"#;
        let (folders, hosts) = import_hosts_json(json).unwrap();
        let bastion = hosts.iter().find(|h| h.address == "bastion.example").unwrap();
        let prod = folders.iter().find(|f| f.name == "Prod").unwrap();
        assert_eq!(prod.defaults.jump_chain.as_deref(), Some(std::slice::from_ref(&bastion.id)), "kept, through the new id");
        let far = folders.iter().find(|f| f.name == "Far").unwrap();
        let chain = far.defaults.jump_chain.clone().unwrap();
        assert!(chain.len() == 1 && chain[0] != "elsewhere" && !hosts.iter().any(|h| h.id == chain[0]));
    }

    #[test]
    fn known_hosts_file_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let blob = "AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT";
        std::fs::write(
            &path,
            format!(
                "Web.example.com,10.0.0.5 ssh-ed25519 {blob}\n[git.example.com]:2222 ssh-ed25519 {blob}\n*.wild ssh-ed25519 {blob}\n|1|adxU714uKaXHp9gZ9c0mSKGaU5c=|eIkImS7wTICuNGpPdX64uzpxORU= ssh-ed25519 {blob}\n@cert-authority *.example.com ssh-ed25519 {blob}\nweb.example.com ssh-ed25519 {blob}\n"
            ),
        )
        .unwrap();
        let records = known_hosts_from_file(&path);
        let names: Vec<(String, u16)> = records.iter().map(|r| (r.host.clone(), r.port)).collect();
        assert_eq!(names, vec![("web.example.com".into(), 22), ("10.0.0.5".into(), 22), ("git.example.com".into(), 2222)]);
        assert!(records.iter().all(|r| r.source == "known_hosts" && r.algorithm == "ssh-ed25519"));
        let blob_bytes = crate::crypto::unb64(blob).unwrap();
        assert_eq!(records[0].fingerprint, crate::keys::fingerprint_of_blob(&blob_bytes));
        assert!(known_hosts_from_file(&dir.path().join("missing")).is_empty());
    }

    // Two hashed entries written by `ssh-keygen -H`.
    const HASHED: &str = "\
|1|adxU714uKaXHp9gZ9c0mSKGaU5c=|eIkImS7wTICuNGpPdX64uzpxORU= ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT
|1|7+A9a5TCmbuWJ+Ia8EUYa5VP3Ok=|nKrznCIcAALvPABav4bDFsP4UTc= ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT
";

    #[test]
    fn scan_reports_every_source() {
        let home = tempfile::tempdir().unwrap();
        let paths = ImportPaths::for_home(home.path());
        let empty = scan_with(&paths);
        assert_eq!(empty.sources.len(), 5);
        assert!(empty.sources.iter().all(|s| !s.found && s.detail == "Not found"));
        let sources: Vec<&str> = empty.sources.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(sources, vec!["sshConfig", "knownHosts", "keys", "putty", "filezilla"]);

        std::fs::create_dir_all(&paths.ssh_dir).unwrap();
        std::fs::write(&paths.ssh_config, "Host a\n  HostName a.example\n  ProxyCommand nc %h %p\nMatch exec true\n  User x\nHost b\n").unwrap();
        std::fs::write(&paths.known_hosts, HASHED).unwrap();
        let key = crate::keys::generate("ed25519", "k").unwrap();
        std::fs::write(paths.ssh_dir.join("id_ed25519"), crate::keys::encode_openssh(&key, None).unwrap().as_bytes()).unwrap();
        std::fs::create_dir_all(&paths.putty_sessions).unwrap();
        std::fs::write(paths.putty_sessions.join("s"), "HostName=p.example\nProtocol=ssh\n").unwrap();
        std::fs::create_dir_all(paths.filezilla.parent().unwrap()).unwrap();
        std::fs::write(&paths.filezilla, FILEZILLA).unwrap();

        let s = scan_with(&paths);
        let by = |name: &str| s.sources.iter().find(|x| x.source == name).unwrap();
        assert_eq!((by("sshConfig").found, by("sshConfig").count), (true, 2));
        assert_eq!(by("knownHosts").count, 2);
        assert!(by("knownHosts").detail.contains("2 hashed"));
        assert_eq!(by("keys").count, 1);
        assert_eq!(s.keys.len(), 1);
        assert_eq!(by("putty").count, 1);
        assert_eq!(by("filezilla").count, 2);
        assert_eq!(s.ssh_config_hosts.len(), 2);
        assert!(s.unsupported_options.contains(&"Match".to_string()));
        assert!(s.unsupported_options.contains(&"ProxyCommand".to_string()));
    }

    #[test]
    fn targets() {
        assert_eq!(split_target("u@h:2200"), (Some("u".into()), "h".into(), Some(2200)));
        assert_eq!(split_target("ssh://h"), (None, "h".into(), None));
        assert_eq!(split_target("[::1]:22"), (None, "::1".into(), Some(22)));
        assert_eq!(split_target("::1"), (None, "::1".into(), None));
        assert_eq!(percent_decode("a%20b%2Fc%zz%%4"), "a b/c%zz%%4");
        assert_eq!(percent_decode("caf%C3%A9 ñ%"), "café ñ%");
    }

    #[test]
    fn csv_export_neutralizes_formulas_and_round_trips() {
        let mut evil = existing("=HYPERLINK(\"http://x\",\"y\")", "a.example", 2200, "@SUM(1)");
        evil.tags = vec!["+1".into(), "-2+3".into()];
        evil.notes = "IdentityFile: /home/me/.ssh/id\n\tlooks, \"quoted\"".into();
        let plain = existing("web", "web.example", 22, "root");
        let lib = Library { hosts: vec![evil.clone(), plain], folders: vec![], identities: vec![], saved_passwords: vec![] };
        let csv = export_hosts_csv(&lib);
        let rows = parse_csv(&csv).unwrap();
        assert_eq!(rows[0], vec!["label", "address", "port", "user", "tags", "notes"]);
        for cell in &rows[1] {
            assert!(!cell.starts_with(FORMULA_START), "a spreadsheet would run {cell:?}");
        }
        assert_eq!(rows[1][0], "'=HYPERLINK(\"http://x\",\"y\")");
        assert_eq!(rows[1][3], "'@SUM(1)");
        assert_eq!(rows[1][4], "'+1;-2+3");
        assert!(!csv.contains("/home/me/.ssh/id"), "key paths are left out");
        assert_eq!(rows[2], vec!["web", "web.example", "22", "root", "", ""]);

        let back = hosts_from_csv(&csv).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!((back[0].label.as_str(), back[0].user.as_str(), back[0].port), (evil.label.as_str(), "@SUM(1)", 2200));
        assert_eq!(back[0].tags, vec!["+1", "-2+3"]);
        assert_eq!(back[0].notes, "looks, \"quoted\"", "trimmed like any cell");
        assert_eq!(unescape_cell("'it's"), "'it's", "only the export's own prefix is removed");
    }

    #[test]
    fn hosts_that_would_skip_their_proxy_are_archived() {
        let cfg = "Host pc\n  HostName 10.1.0.1\n  ProxyCommand nc -X 5 -x proxy:1080 %h %p\nHost lost\n  HostName 10.1.0.2\n  ProxyJump nowhere\nHost fine\n  HostName fine.example\n  IdentitiesOnly yes\n  IdentityFile ~/.ssh/id_fine\n";
        let hosts = hosts_from_ssh_config(&parse_str(cfg, Path::new("/")), &[]);
        let get = |label: &str| hosts.iter().find(|h| h.label == label).unwrap();
        for label in ["pc", "lost"] {
            let h = get(label);
            assert!(h.archived, "{label}");
            assert!(h.notes.contains("Archived on import"), "{}", h.notes);
            assert!(h.jump_chain.is_empty());
        }
        let fine = get("fine");
        assert!(!fine.archived);
        assert!(fine.notes.contains("IdentitiesOnly: yes"));

        // A Match block that may set a proxy, and a ProxyCommand hidden behind full notes.
        let mut cfg = String::from("Host m\n  HostName m.example\nMatch exec \"on-vpn\"\n  ProxyJump gw\nHost *\n");
        for i in 0..70 {
            cfg.push_str(&format!("  LocalForward junk{i}\n"));
        }
        cfg.push_str("  ProxyCommand nc %h %p\nHost n\n");
        let hosts = hosts_from_ssh_config(&parse_str(&cfg, Path::new("/")), &[]);
        assert!(hosts.iter().all(|h| h.archived), "{hosts:?}");
        assert!(hosts.iter().find(|h| h.label == "n").unwrap().notes.contains("ProxyCommand"));

        let putty = parse_putty_session("proxied", "HostName=p.example\nProtocol=ssh\nProxyMethod=2\n").unwrap();
        assert!(putty.archived && putty.notes.contains("proxy"));
        assert!(!parse_putty_session("direct", "HostName=d.example\nProtocol=ssh\nProxyMethod=0\n").unwrap().archived);
    }

    #[test]
    fn revoked_keys_are_not_imported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let revoked = "AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT";
        let good = crate::keys::public_line(&crate::keys::generate("ed25519", "k").unwrap());
        let good = good.split_whitespace().nth(1).unwrap();
        std::fs::write(&path, format!("bad.example ssh-ed25519 {revoked}\n@revoked * ssh-ed25519 {revoked}\nok.example ssh-ed25519 {good}\n")).unwrap();
        let records = known_hosts_from_file(&path);
        assert_eq!(records.iter().map(|r| r.host.as_str()).collect::<Vec<_>>(), vec!["ok.example"]);
    }

    #[test]
    fn bounded_reads() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small");
        std::fs::write(&small, "abc").unwrap();
        assert_eq!(read_file_limited(&small, 3).unwrap(), b"abc");
        assert!(read_file_limited(&small, 2).unwrap_err().to_string().contains("too large"));
        assert!(read_file_limited(dir.path(), 1024).is_err(), "a folder");
        assert!(read_file_limited(&dir.path().join("missing"), 1024).is_err());
        #[cfg(unix)]
        {
            // A FIFO nobody writes to would block a plain open forever.
            let fifo = dir.path().join("fifo");
            let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert!(read_file_limited(&fifo, 1024).unwrap_err().to_string().contains("not a regular file"));
        }
        // Reports a size of 0 and streams far more than any limit.
        #[cfg(target_os = "linux")]
        if std::fs::File::open("/proc/self/pagemap").is_ok() {
            let err = read_file_limited(Path::new("/proc/self/pagemap"), 1024 * 1024).unwrap_err();
            assert!(err.to_string().contains("too large"), "{err}");
        }
    }
}
