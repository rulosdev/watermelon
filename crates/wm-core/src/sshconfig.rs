//! ~/.ssh/config and known_hosts parsing.
//!
//! The config parser follows OpenSSH semantics where they matter for an import:
//! case-insensitive keywords, `Key value` / `Key=value`, quoting, `Host` blocks with
//! several patterns (first value obtained wins), `Include` (with globs, relative to the
//! config's folder) and `Match all`. Other `Match` blocks are reported, not evaluated.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hmac::{KeyInit, Mac};
use serde::Serialize;

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForwardSpec {
    pub bind_address: String,
    pub bind_port: u16,
    pub dest_host: String,
    pub dest_port: u16,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
    pub proxy_jump: Vec<String>,
    pub local_forwards: Vec<ForwardSpec>,
    pub remote_forwards: Vec<ForwardSpec>,
    pub dynamic_forwards: Vec<ForwardSpec>,
    pub forward_agent: Option<bool>,
    /// `IdentitiesOnly yes`: only the configured keys may be offered, not every agent key.
    pub identities_only: Option<bool>,
    /// A ProxyCommand applies. Watermelon doesn't run it, so this host can't be reached as
    /// configured. Set whatever the (capped) `unsupported` list says.
    pub proxy_command: bool,
    /// A `Match` block that isn't evaluated sets ProxyJump or ProxyCommand and may apply to
    /// this host, so its real route may go through a proxy.
    pub proxy_in_match: bool,
    pub unsupported: Vec<String>,
}

/// Hosts plus the notes that do not belong to a single host.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedSshConfig {
    pub hosts: Vec<SshConfigHost>,
    /// Constructs skipped for every host, e.g. "Match" or "Include loop: …".
    pub unsupported: Vec<String>,
}

/// OpenSSH refuses deeper include chains too.
const MAX_INCLUDE_DEPTH: usize = 16;
/// Upper bound on files pulled in through includes (globs can be broad).
const MAX_INCLUDED_FILES: usize = 256;
/// Host names collected from one config (with includes).
const MAX_ALIASES: usize = 10_000;
/// Config files above this size are not read.
const MAX_CONFIG_SIZE: u64 = 4 * 1024 * 1024;
/// Text parsed for one config, counting a file again each time it is included.
const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Lines with a keyword (Host and Match lines included) read from one config.
const MAX_LINES: usize = 100_000;
/// Host patterns longer than this are ignored.
const MAX_PATTERN: usize = 1024;
/// Forwards, identity files and notes kept for one host.
const MAX_PER_HOST: usize = 64;
/// Matching work allowed for evaluating every host. The welcome scan runs at every launch
/// until onboarding is done, so a crafted config must not be able to stall it.
const MAX_STEPS: u64 = 100_000_000;
/// What touching the disk costs from that budget: each Include line, and each folder entry
/// a glob reads.
const FS_STEP_COST: u64 = 100;

/// Parses a config file, following `Include` (relative to ~/.ssh, globs allowed).
/// Relative includes resolve against the folder that holds `path`, which is ~/.ssh
/// for the usual `~/.ssh/config`.
pub fn parse_file(path: &Path) -> crate::Result<Vec<SshConfigHost>> {
    Ok(parse_file_full(path)?.hosts)
}

/// Like [`parse_file`], with the global notes.
pub fn parse_file_full(path: &Path) -> crate::Result<ParsedSshConfig> {
    let text = read_limited(path)?;
    let base = path.parent().map(Path::to_path_buf).unwrap_or_else(|| crate::paths::home_dir().join(".ssh"));
    let mut p = Parser::new(base);
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    p.bytes = text.len();
    p.stack.push(canonical);
    p.parse_text(&text, 0, 0);
    Ok(p.finish())
}

pub fn parse_str(text: &str, base_dir: &Path) -> Vec<SshConfigHost> {
    parse_str_full(text, base_dir).hosts
}

/// Like [`parse_str`], with the global notes.
pub fn parse_str_full(text: &str, base_dir: &Path) -> ParsedSshConfig {
    let mut p = Parser::new(base_dir.to_path_buf());
    p.parse_text(text, 0, 0);
    p.finish()
}

/// Bounded on the open file: the size on disk can lie (`Include /proc/self/pagemap`).
fn read_limited(path: &Path) -> crate::Result<String> {
    let bytes = crate::import::read_file_limited(path, MAX_CONFIG_SIZE)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// One `Host` pattern, lowercased once when it is read.
#[derive(Clone, Debug)]
struct Pattern {
    negated: bool,
    /// Has `*` or `?`.
    wild: bool,
    text: Vec<char>,
}

impl Pattern {
    fn new(p: &str) -> Self {
        let (negated, rest) = match p.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, p),
        };
        Pattern { negated, wild: rest.contains(['*', '?']), text: rest.to_lowercase().chars().collect() }
    }
}

/// When a directive applies.
#[derive(Clone, Debug)]
enum Cond {
    Always,
    Never,
    Patterns(Vec<Pattern>),
}

/// Which blocks need matching for a host name, built once for all names. Blocks that only
/// list plain names are found through `named`, so a config with thousands of `Host name`
/// blocks costs a lookup per host instead of a match against every block.
struct Index {
    /// Lowercase name -> blocks whose patterns are all plain names and include it.
    named: HashMap<String, Vec<usize>>,
    /// Blocks with wildcards or negations, `Match all` and the top level.
    other: Vec<usize>,
    /// The directives of each block, as ranges in file order.
    runs: HashMap<usize, Vec<Range<usize>>>,
}

/// A block condition, nested inside the block that included its file (if any): a
/// `Host` line in a file included from `Host work` only applies to hosts matching both.
struct Scope {
    parent: Option<usize>,
    cond: Cond,
}

struct Directive {
    cond: usize,
    keyword: String,
    args: Vec<String>,
}

struct Parser {
    base_dir: PathBuf,
    scopes: Vec<Scope>,
    directives: Vec<Directive>,
    /// Concrete host names, with the scope of the `Host` line that named them.
    aliases: Vec<(String, usize)>,
    unsupported: Vec<String>,
    /// Files currently being read (include loop guard).
    stack: Vec<PathBuf>,
    included: usize,
    /// Text of every file read so far, by canonical path: each one is read from disk once.
    files: HashMap<PathBuf, Rc<str>>,
    /// Bytes parsed so far, includes counted each time.
    bytes: usize,
    lines: usize,
    /// A limit was hit: nothing more is read.
    full: bool,
    /// Matching work left (see [`MAX_STEPS`]).
    steps: Cell<u64>,
    /// The `host` / `originalhost` pattern lists of each `Match` block that isn't `all`
    /// (all must match for the block to apply; other criteria can't be evaluated here).
    match_hosts: HashMap<usize, Vec<Vec<Pattern>>>,
    /// Those `Match` blocks that set ProxyJump or ProxyCommand, themselves or in blocks
    /// nested inside them.
    proxied_matches: Vec<usize>,
}

impl Parser {
    fn new(base_dir: PathBuf) -> Self {
        Parser {
            base_dir,
            scopes: vec![Scope { parent: None, cond: Cond::Always }],
            directives: Vec::new(),
            aliases: Vec::new(),
            unsupported: Vec::new(),
            stack: Vec::new(),
            included: 0,
            files: HashMap::new(),
            bytes: 0,
            lines: 0,
            full: false,
            steps: Cell::new(MAX_STEPS),
            match_hosts: HashMap::new(),
            proxied_matches: Vec::new(),
        }
    }

    fn note(&mut self, what: String) {
        if !self.unsupported.contains(&what) {
            self.unsupported.push(what);
        }
    }

    /// Reads `text` whose directives start under condition `cond`. Returns nothing: the
    /// condition active at the end of an included file does not leak into the parent.
    fn parse_text(&mut self, text: &str, cond: usize, depth: usize) {
        let mut cur = cond;
        // Blocks opened in this file nest inside the block that included it.
        let parent = (cond != 0).then_some(cond);
        for raw in text.lines() {
            if self.full {
                return;
            }
            let Some((keyword, args)) = split_line(raw) else { continue };
            self.lines += 1;
            if self.lines > MAX_LINES {
                self.full = true;
                self.note(format!("The config has more than {MAX_LINES} lines: the rest was not read"));
                return;
            }
            match keyword.as_str() {
                "host" => {
                    let scope = self.scopes.len();
                    let mut patterns = Vec::with_capacity(args.len());
                    for p in &args {
                        if p.len() > MAX_PATTERN {
                            self.note("Host: a pattern longer than 1 KiB was ignored".to_string());
                            continue;
                        }
                        if is_concrete(p) {
                            if self.aliases.len() < MAX_ALIASES {
                                self.aliases.push((p.clone(), scope));
                            } else {
                                self.note(format!("More than {MAX_ALIASES} hosts: the rest were left out"));
                            }
                        }
                        patterns.push(Pattern::new(p));
                    }
                    let cond = if patterns.is_empty() { Cond::Never } else { Cond::Patterns(patterns) };
                    self.scopes.push(Scope { parent, cond });
                    cur = scope;
                }
                "match" => {
                    let all = args.len() == 1 && args[0].eq_ignore_ascii_case("all");
                    if !all {
                        self.note("Match".to_string());
                        self.match_hosts.insert(self.scopes.len(), match_host_criteria(&args));
                    }
                    self.scopes.push(Scope { parent, cond: if all { Cond::Always } else { Cond::Never } });
                    cur = self.scopes.len() - 1;
                }
                "include" => {
                    for pattern in &args {
                        // Once nothing more would be read, don't even look at the disk:
                        // a config can hold many thousands of Include lines.
                        if self.included >= MAX_INCLUDED_FILES {
                            self.note("Include: too many files".to_string());
                            break;
                        }
                        if self.bytes >= MAX_TOTAL_BYTES {
                            self.note(format!("Include: skipped, the config with its includes is over {} MiB", MAX_TOTAL_BYTES >> 20));
                            break;
                        }
                        if self.spend(FS_STEP_COST).is_none() {
                            self.full = true;
                            return;
                        }
                        for file in self.expand_include(pattern) {
                            self.include_file(&file, cur, depth);
                        }
                    }
                }
                _ => {
                    let sets_proxy = matches!(keyword.as_str(), "proxyjump" | "proxycommand") && args.first().is_some_and(|a| !a.eq_ignore_ascii_case("none"));
                    if sets_proxy {
                        self.mark_proxied_match(cur);
                    }
                    self.directives.push(Directive { cond: cur, keyword, args });
                }
            }
        }
    }

    fn include_file(&mut self, file: &Path, cond: usize, depth: usize) {
        let canonical = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        if depth + 1 > MAX_INCLUDE_DEPTH || self.stack.contains(&canonical) {
            self.note(format!("Include loop: {}", file.display()));
            return;
        }
        if self.included >= MAX_INCLUDED_FILES {
            self.note("Include: too many files".to_string());
            return;
        }
        // Missing files, folders, FIFOs and devices are skipped quietly, as ssh does.
        if !canonical.is_file() {
            return;
        }
        // A file included again (one shared file inside several Host blocks is a normal
        // pattern) is parsed again, but read from disk once; the byte budget below is what
        // bounds a file included over and over.
        let text = match self.files.get(&canonical) {
            Some(t) => t.clone(),
            None => match read_limited(&canonical) {
                Ok(t) => {
                    let t: Rc<str> = t.into();
                    self.files.insert(canonical.clone(), t.clone());
                    t
                }
                Err(crate::Error::Io(_)) => return,
                Err(e) => {
                    self.note(format!("Include: {e}"));
                    return;
                }
            },
        };
        if self.bytes + text.len() > MAX_TOTAL_BYTES {
            self.note(format!("Include {}: skipped, the config with its includes is over {} MiB", file.display(), MAX_TOTAL_BYTES >> 20));
            return;
        }
        self.bytes += text.len();
        self.included += 1;
        self.stack.push(canonical);
        self.parse_text(&text, cond, depth + 1);
        self.stack.pop();
    }

    fn expand_include(&self, pattern: &str) -> Vec<PathBuf> {
        let expanded = expand_tilde(pattern);
        let path = PathBuf::from(&expanded);
        let path = if path.is_absolute() { path } else { self.base_dir.join(path) };
        glob_paths(&path, &self.steps)
    }

    /// Records the `Match` block (if any) that encloses `scope` as one that sets a proxy.
    fn mark_proxied_match(&mut self, scope: usize) {
        let mut cur = Some(scope);
        while let Some(i) = cur {
            if self.match_hosts.contains_key(&i) {
                if !self.proxied_matches.contains(&i) {
                    self.proxied_matches.push(i);
                }
                return;
            }
            cur = self.scopes[i].parent;
        }
    }

    /// Whether one of the `Match` blocks that set a proxy may apply to this host: its
    /// enclosing blocks match, and so does each `host`/`originalhost` criterion (against
    /// the alias or the final host name; either counts, to stay on the safe side).
    fn proxy_match_may_apply(&self, name: &[char], hostname: &[char], memo: &mut HashMap<usize, bool>) -> Option<bool> {
        'blocks: for &m in &self.proxied_matches {
            self.spend(1)?;
            if let Some(p) = self.scopes[m].parent
                && !self.scope_matches(p, name, memo)?
            {
                continue;
            }
            for list in self.match_hosts.get(&m).map(Vec::as_slice).unwrap_or_default() {
                if !self.patterns_match(list, name)? && !self.patterns_match(list, hostname)? {
                    continue 'blocks;
                }
            }
            return Some(true);
        }
        Some(false)
    }

    /// Takes `n` steps of matching work; None once the budget is spent.
    fn spend(&self, n: u64) -> Option<()> {
        let left = self.steps.get();
        self.steps.set(left.saturating_sub(n));
        (left >= n).then_some(())
    }

    fn patterns_match(&self, patterns: &[Pattern], name: &[char]) -> Option<bool> {
        let mut positive = false;
        for p in patterns {
            let hit = if p.wild { glob_match_limited(&p.text, name, &self.steps)? } else { p.text == name };
            if hit && p.negated {
                return Some(false);
            }
            positive |= hit;
        }
        Some(positive)
    }

    /// Whether a block applies to a (lowercase) name, its enclosing blocks included.
    /// Answers are kept in `memo`, per name. None once the work budget is spent.
    fn scope_matches(&self, scope: usize, name: &[char], memo: &mut HashMap<usize, bool>) -> Option<bool> {
        if let Some(&m) = memo.get(&scope) {
            return Some(m);
        }
        self.spend(1)?;
        let s = &self.scopes[scope];
        let own = match &s.cond {
            Cond::Always => true,
            Cond::Never => false,
            Cond::Patterns(p) => self.patterns_match(p, name)?,
        };
        let all = own
            && match s.parent {
                Some(p) => self.scope_matches(p, name, memo)?,
                None => true,
            };
        memo.insert(scope, all);
        Some(all)
    }

    fn index(&self) -> Index {
        let mut named: HashMap<String, Vec<usize>> = HashMap::new();
        let mut other = Vec::new();
        for (i, s) in self.scopes.iter().enumerate() {
            match &s.cond {
                Cond::Never => {}
                Cond::Patterns(ps) if ps.iter().all(|p| !p.negated && !p.wild) => {
                    for p in ps {
                        let blocks = named.entry(p.text.iter().collect()).or_default();
                        if blocks.last() != Some(&i) {
                            blocks.push(i);
                        }
                    }
                }
                _ => other.push(i),
            }
        }
        let mut runs: HashMap<usize, Vec<Range<usize>>> = HashMap::new();
        let mut start = 0;
        for i in 1..=self.directives.len() {
            if i == self.directives.len() || self.directives[i].cond != self.directives[start].cond {
                runs.entry(self.directives[start].cond).or_default().push(start..i);
                start = i;
            }
        }
        Index { named, other, runs }
    }

    fn finish(self) -> ParsedSshConfig {
        let index = self.index();
        let mut seen: HashSet<String> = HashSet::new();
        let mut hosts = Vec::new();
        let mut complete = true;
        for (alias, scope) in &self.aliases {
            let lower = alias.to_lowercase();
            if seen.contains(&lower) {
                continue;
            }
            let name: Vec<char> = lower.chars().collect();
            let mut memo = HashMap::new();
            // A name in a nested block that its enclosing block excludes can never be used.
            match self.scope_matches(*scope, &name, &mut memo) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    complete = false;
                    break;
                }
            }
            match self.resolve(alias, &lower, &name, &index, &mut memo) {
                Some(h) => hosts.push(h),
                // A host evaluated halfway could get the wrong address: none of it is kept.
                None => {
                    complete = false;
                    break;
                }
            }
            seen.insert(lower);
        }
        let mut unsupported = self.unsupported;
        if !complete {
            unsupported.push(format!("The config is too complex to evaluate: only the first {} hosts were read", hosts.len()));
        }
        ParsedSshConfig { hosts, unsupported }
    }

    /// Evaluates the config for one alias: first value wins, lists accumulate. None when the
    /// work budget runs out.
    fn resolve(&self, alias: &str, lower: &str, name: &[char], index: &Index, memo: &mut HashMap<usize, bool>) -> Option<SshConfigHost> {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let named = index.named.get(lower).map(Vec::as_slice).unwrap_or_default();
        for &scope in named.iter().chain(&index.other) {
            self.spend(1)?;
            if self.scope_matches(scope, name, memo)?
                && let Some(r) = index.runs.get(&scope)
            {
                ranges.extend(r.iter().cloned());
            }
        }
        ranges.sort_unstable_by_key(|r| r.start);

        let mut h = SshConfigHost { alias: alias.to_string(), ..Default::default() };
        let mut hostname: Option<String> = None;
        let mut proxy_jump: Option<Vec<String>> = None;
        let mut proxy_command_seen = false;
        let mut raw_identities: Vec<String> = Vec::new();
        let note = |h: &mut SshConfigHost, s: &str| {
            if h.unsupported.len() < MAX_PER_HOST && !h.unsupported.iter().any(|u| u == s) {
                h.unsupported.push(s.to_string());
            }
        };
        let room = |list: &Vec<ForwardSpec>| list.len() < MAX_PER_HOST;
        for d in ranges.into_iter().flat_map(|r| &self.directives[r]) {
            self.spend(1)?;
            let first = d.args.first().map(String::as_str).unwrap_or("");
            match d.keyword.as_str() {
                "hostname" if hostname.is_none() && !first.is_empty() => hostname = Some(first.to_string()),
                "user" if h.user.is_none() && !first.is_empty() => h.user = Some(first.to_string()),
                "port" if h.port.is_none() => {
                    if let Ok(p) = first.parse::<u16>()
                        && p > 0
                    {
                        h.port = Some(p);
                    }
                }
                "identityfile" if !first.is_empty() && !first.eq_ignore_ascii_case("none") && raw_identities.len() < MAX_PER_HOST => {
                    if !raw_identities.iter().any(|i| i == first) {
                        raw_identities.push(first.to_string());
                    }
                }
                "identitiesonly" if h.identities_only.is_none() && !first.is_empty() => {
                    h.identities_only = Some(matches!(first.to_ascii_lowercase().as_str(), "yes" | "true"));
                }
                "proxyjump" if proxy_jump.is_none() && !proxy_command_seen && !first.is_empty() => {
                    proxy_jump = Some(if first.eq_ignore_ascii_case("none") {
                        Vec::new()
                    } else {
                        d.args.join(",").split(',').map(str::trim).filter(|s| !s.is_empty()).take(MAX_PER_HOST).map(str::to_string).collect()
                    });
                }
                "proxycommand" if proxy_jump.is_none() && !proxy_command_seen => {
                    proxy_command_seen = true;
                    if !first.eq_ignore_ascii_case("none") {
                        h.proxy_command = true;
                        note(&mut h, "ProxyCommand");
                    }
                }
                "localforward" if room(&h.local_forwards) => match parse_forward(&d.args) {
                    Some(f) => h.local_forwards.push(f),
                    None => note(&mut h, &format!("LocalForward {}", d.args.join(" "))),
                },
                "remoteforward" if room(&h.remote_forwards) => match parse_forward(&d.args) {
                    Some(f) => h.remote_forwards.push(f),
                    None => note(&mut h, &format!("RemoteForward {}", d.args.join(" "))),
                },
                "dynamicforward" if room(&h.dynamic_forwards) => match parse_listen(first, DEFAULT_BIND) {
                    Some((bind_address, bind_port)) if d.args.len() == 1 => {
                        h.dynamic_forwards.push(ForwardSpec { bind_address, bind_port, dest_host: String::new(), dest_port: 0 })
                    }
                    _ => note(&mut h, &format!("DynamicForward {}", d.args.join(" "))),
                },
                "forwardagent" if h.forward_agent.is_none() && !first.is_empty() => {
                    h.forward_agent = Some(!matches!(first.to_ascii_lowercase().as_str(), "no" | "false"));
                }
                "localcommand" => note(&mut h, "LocalCommand"),
                "permitlocalcommand" if first.eq_ignore_ascii_case("yes") || first.eq_ignore_ascii_case("true") => {
                    note(&mut h, "PermitLocalCommand")
                }
                "knownhostscommand" => note(&mut h, "KnownHostsCommand"),
                "remotecommand" if !first.eq_ignore_ascii_case("none") => note(&mut h, "RemoteCommand"),
                _ => {}
            }
        }
        let hostname = hostname.map(|n| expand_hostname(&n, alias)).unwrap_or_else(|| alias.to_string());
        let host_chars: Vec<char> = hostname.to_lowercase().chars().collect();
        h.proxy_in_match = self.proxy_match_may_apply(name, &host_chars, memo)?;
        h.proxy_jump = proxy_jump.unwrap_or_default();
        let ctx = TokenContext { alias, hostname: &hostname, user: h.user.as_deref(), port: h.port.unwrap_or(22) };
        h.identity_files = raw_identities.iter().map(|i| expand_tokens(&expand_tilde(i), &ctx)).collect();
        h.hostname = hostname;
        Some(h)
    }
}

/// The pattern lists of the `host` and `originalhost` criteria of a `Match` line. Keywords
/// without an argument (`all`, `canonical`, `final`) are skipped; every other criterion,
/// negated ones included, can't be evaluated here and doesn't narrow anything.
fn match_host_criteria(args: &[String]) -> Vec<Vec<Pattern>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let kw = args[i].to_ascii_lowercase();
        if matches!(kw.as_str(), "all" | "canonical" | "final") {
            i += 1;
            continue;
        }
        if matches!(kw.as_str(), "host" | "originalhost")
            && let Some(list) = args.get(i + 1)
        {
            let patterns: Vec<Pattern> = list.split(',').filter(|p| !p.is_empty() && p.len() <= MAX_PATTERN).map(Pattern::new).collect();
            // A list left empty can't be judged: it narrows nothing.
            if !patterns.is_empty() {
                out.push(patterns);
            }
        }
        i += 2;
    }
    out
}

/// A pattern that names one host (no wildcards, not negated).
fn is_concrete(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('!') && !p.contains(['*', '?'])
}

/// Splits one config line into a lowercase keyword and its arguments.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let keyword = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        rest = r.trim_start();
    }
    Some((keyword, split_args(rest)))
}

/// Splits arguments with shell-like quoting: "double", 'single', backslash escapes,
/// and a `#` at the start of an argument ends the line.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            None | Some('#') => break,
            _ => {}
        }
        let mut arg = String::new();
        let mut quote: Option<char> = None;
        while let Some(&c) = chars.peek() {
            match quote {
                Some(q) if c == q => {
                    quote = None;
                    chars.next();
                }
                Some('"') if c == '\\' => {
                    chars.next();
                    match chars.next() {
                        Some(n @ ('"' | '\\')) => arg.push(n),
                        Some(n) => {
                            arg.push('\\');
                            arg.push(n);
                        }
                        None => arg.push('\\'),
                    }
                }
                Some(_) => {
                    arg.push(c);
                    chars.next();
                }
                None if c.is_whitespace() => break,
                None if c == '"' || c == '\'' => {
                    quote = Some(c);
                    chars.next();
                }
                None if c == '\\' => {
                    chars.next();
                    match chars.next() {
                        Some(n @ ('"' | '\'' | '\\' | ' ' | '\t')) => arg.push(n),
                        Some(n) => {
                            arg.push('\\');
                            arg.push(n);
                        }
                        None => arg.push('\\'),
                    }
                }
                None => {
                    arg.push(c);
                    chars.next();
                }
            }
        }
        out.push(arg);
    }
    out
}

/// OpenSSH-style wildcard match (`*`, `?`), case-insensitive.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    glob_match(&p, &t)
}

/// Case-sensitive wildcard match, for file names.
fn wildcard_match_exact(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match(&p, &t)
}

/// Iterative `*` / `?` matcher with single-star backtracking (linear in practice).
fn glob_match(p: &[char], t: &[char]) -> bool {
    glob_match_limited(p, t, &Cell::new(u64::MAX)).unwrap_or(false)
}

/// [`glob_match`] that takes one step from `steps` per iteration, and gives up (None)
/// when they run out: crafted patterns like `*a*a*a…b` make it quadratic.
fn glob_match_limited(p: &[char], t: &[char], steps: &Cell<u64>) -> Option<bool> {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    let mut left = steps.get();
    while ti < t.len() {
        if left == 0 {
            steps.set(0);
            return None;
        }
        left -= 1;
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            steps.set(left);
            return Some(false);
        }
    }
    steps.set(left);
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    Some(pi == p.len())
}

/// A pattern list matches when a positive pattern matches and no negated one does.
fn match_pattern_list(name: &str, patterns: &[String]) -> bool {
    let mut positive = false;
    for p in patterns {
        if let Some(neg) = p.strip_prefix('!') {
            if wildcard_match(neg, name) {
                return false;
            }
        } else if wildcard_match(p, name) {
            positive = true;
        }
    }
    positive
}

fn expand_tilde(s: &str) -> String {
    if s == "~" {
        return crate::paths::home_dir().to_string_lossy().into_owned();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return crate::paths::home_dir().join(rest).to_string_lossy().into_owned();
    }
    s.to_string()
}

fn expand_hostname(name: &str, alias: &str) -> String {
    let mut out = String::new();
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(alias),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

struct TokenContext<'a> {
    alias: &'a str,
    hostname: &'a str,
    user: Option<&'a str>,
    port: u16,
}

/// The `%` tokens OpenSSH accepts in IdentityFile.
fn expand_tokens(s: &str, ctx: &TokenContext<'_>) -> String {
    let local_user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('d') => out.push_str(&crate::paths::home_dir().to_string_lossy()),
            Some('h') => out.push_str(ctx.hostname),
            Some('n') => out.push_str(ctx.alias),
            Some('p') => out.push_str(&ctx.port.to_string()),
            Some('r') => out.push_str(ctx.user.unwrap_or(&local_user)),
            Some('u') => out.push_str(&local_user),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

const DEFAULT_BIND: &str = "127.0.0.1";

/// `[bind:]port`, `bind/port`, `[v6]:port`. Unix sockets are not supported.
fn parse_listen(s: &str, default_bind: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.is_empty() || s.starts_with('/') || s.starts_with('~') {
        return None;
    }
    let (bind, port) = split_host_port(s).unwrap_or(("", s));
    let had_bind = s != port;
    let port: u16 = port.parse().ok()?;
    let bind = match bind {
        _ if !had_bind => default_bind.to_string(),
        "" | "*" => "0.0.0.0".to_string(),
        b => b.to_string(),
    };
    Some((bind, port))
}

/// `host:port`, `host/port`, `[v6]:port`.
fn parse_dest(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.starts_with('/') || s.starts_with('~') {
        return None;
    }
    let (host, port) = split_host_port(s)?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port.parse().ok()?))
}

fn split_host_port(s: &str) -> Option<(&str, &str)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':').or_else(|| after.strip_prefix('/'))?;
        return Some((host, port));
    }
    if let Some((h, p)) = s.rsplit_once('/') {
        return Some((h, p));
    }
    if s.matches(':').count() == 1 {
        return s.split_once(':');
    }
    None
}

/// `listen dest`. A RemoteForward with only a port (a SOCKS proxy on the server) and
/// Unix socket forwards return None.
fn parse_forward(args: &[String]) -> Option<ForwardSpec> {
    let [listen, dest] = args else { return None };
    let (bind_address, bind_port) = parse_listen(listen, DEFAULT_BIND)?;
    let (dest_host, dest_port) = parse_dest(dest)?;
    Some(ForwardSpec { bind_address, bind_port, dest_host, dest_port })
}

/// Expands `*`, `?` in any component of `path`. Results are sorted, like glob(3). Every
/// folder entry read costs [`FS_STEP_COST`] from `steps`; when they run out the expansion
/// stops (and the parser's evaluation will report the config as too complex).
fn glob_paths(path: &Path, steps: &Cell<u64>) -> Vec<PathBuf> {
    use std::path::Component;
    let mut current: Vec<PathBuf> = vec![PathBuf::new()];
    for comp in path.components() {
        let part = comp.as_os_str().to_string_lossy();
        let wild = matches!(comp, Component::Normal(_)) && part.contains(['*', '?']);
        let mut next = Vec::new();
        for base in &current {
            if !wild {
                next.push(base.join(comp.as_os_str()));
                continue;
            }
            let Ok(entries) = std::fs::read_dir(if base.as_os_str().is_empty() { Path::new(".") } else { base }) else { continue };
            let mut names: Vec<String> = entries
                .flatten()
                .take_while(|_| {
                    let left = steps.get();
                    steps.set(left.saturating_sub(FS_STEP_COST));
                    left >= FS_STEP_COST
                })
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| (!n.starts_with('.') || part.starts_with('.')) && wildcard_match_exact(&part, n))
                .collect();
            names.sort();
            next.extend(names.into_iter().map(|n| base.join(n)));
        }
        current = next;
        if current.len() > MAX_INCLUDED_FILES {
            current.truncate(MAX_INCLUDED_FILES);
        }
    }
    current.retain(|p| !p.as_os_str().is_empty());
    current
}

// ----------------------------------------------------------------- known_hosts

#[derive(Clone, Debug, PartialEq)]
pub struct KnownHostsEntry {
    pub patterns: Vec<String>,
    /// (salt, hash) for hashed "|1|" entries.
    pub hashed: Option<(Vec<u8>, Vec<u8>)>,
    /// "@cert-authority" / "@revoked"
    pub marker: Option<String>,
    pub algorithm: String,
    pub key_b64: String,
}

pub fn parse_known_hosts(text: &str) -> Vec<KnownHostsEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let Some(mut first) = tokens.next() else { continue };
        let mut marker = None;
        if first.starts_with('@') {
            let m = first.to_ascii_lowercase();
            if m != "@cert-authority" && m != "@revoked" {
                continue;
            }
            marker = Some(m);
            let Some(next) = tokens.next() else { continue };
            first = next;
        }
        let (Some(algorithm), Some(key_b64)) = (tokens.next(), tokens.next()) else { continue };
        if !key_b64.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=') {
            continue;
        }
        let (patterns, hashed) = if let Some(rest) = first.strip_prefix("|1|") {
            let Some((salt, hash)) = rest.split_once('|') else { continue };
            let (Ok(salt), Ok(hash)) = (crate::crypto::unb64(salt), crate::crypto::unb64(hash)) else { continue };
            if hash.len() != 20 {
                continue;
            }
            (vec![first.to_string()], Some((salt, hash)))
        } else {
            (first.split(',').filter(|p| !p.is_empty()).map(str::to_string).collect(), None)
        };
        out.push(KnownHostsEntry { patterns, hashed, marker, algorithm: algorithm.to_string(), key_b64: key_b64.to_string() });
    }
    out
}

/// The name known_hosts uses for host:port: "host" for 22, "[host]:port" otherwise.
pub fn known_hosts_name(host: &str, port: u16) -> String {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']').to_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// HMAC-SHA1 of `name` keyed by `salt`, as in hashed known_hosts entries.
pub fn hash_known_host(salt: &[u8], name: &str) -> Vec<u8> {
    let mut mac = hmac::Hmac::<sha1::Sha1>::new_from_slice(salt).expect("HMAC accepts any key length");
    mac.update(name.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Entries matching host:port (handles "[host]:port", hashed entries and "!" negation).
pub fn known_hosts_lookup<'a>(entries: &'a [KnownHostsEntry], host: &str, port: u16) -> Vec<&'a KnownHostsEntry> {
    let name = known_hosts_name(host, port);
    // Some tools write "[host]:22"; accept it for the default port as well.
    let alt = (port == 22).then(|| format!("[{name}]:22"));
    entries
        .iter()
        .filter(|e| match &e.hashed {
            Some((salt, hash)) => {
                let h = hash_known_host(salt, &name);
                h == *hash || alt.as_ref().is_some_and(|a| hash_known_host(salt, a) == *hash)
            }
            None => match_pattern_list(&name, &e.patterns) || alt.as_ref().is_some_and(|a| match_pattern_list(a, &e.patterns)),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> String {
        crate::paths::home_dir().to_string_lossy().into_owned()
    }

    fn by_alias<'a>(hosts: &'a [SshConfigHost], alias: &str) -> &'a SshConfigHost {
        hosts.iter().find(|h| h.alias == alias).unwrap_or_else(|| panic!("no {alias} in {hosts:#?}"))
    }

    #[test]
    fn basic_blocks_and_first_match_wins() {
        let cfg = r#"
# global section applies to every host
ServerAliveInterval 30
User globaluser

Host web1 web2
    HostName 10.0.0.%h-ignored
    Port 2222

host WEB1
    HostName web1.example.com
    User=alice
    Port 22

Host *.example.com !secret.example.com
    User wildcard

Host db
  HOSTNAME db.internal   # trailing comment
  IdentityFile ~/.ssh/id_db
  IdentityFile "/path with spaces/key"
  identityfile=%d/.ssh/%r@%h
  ForwardAgent yes

Host *
    User fallback
    Port 2200
    IdentityFile ~/.ssh/id_default
"#;
        let hosts = parse_str(cfg, Path::new("/nonexistent"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["web1", "web2", "db"]);

        let web1 = by_alias(&hosts, "web1");
        // The global User comes first, so it wins over every later block.
        assert_eq!(web1.user.as_deref(), Some("globaluser"));
        assert_eq!(web1.port, Some(2222));
        assert_eq!(web1.hostname, "10.0.0.web1-ignored");
        let web2 = by_alias(&hosts, "web2");
        assert_eq!(web2.hostname, "10.0.0.web2-ignored");

        let db = by_alias(&hosts, "db");
        assert_eq!(db.hostname, "db.internal");
        assert_eq!(db.port, Some(2200));
        assert_eq!(db.forward_agent, Some(true));
        assert_eq!(
            db.identity_files,
            vec![
                Path::new(&home()).join(".ssh/id_db").to_string_lossy().into_owned(),
                "/path with spaces/key".to_string(),
                format!("{}/.ssh/globaluser@db.internal", home()),
                Path::new(&home()).join(".ssh/id_default").to_string_lossy().into_owned(),
            ]
        );
    }

    #[test]
    fn wildcard_defaults_and_negation() {
        let cfg =
            "Host *.prod !bastion.prod\n  User deploy\n  ProxyJump bastion.prod\nHost app.prod bastion.prod\n  Port 2022\nHost *\n  User root\n";
        let hosts = parse_str(cfg, Path::new("/"));
        let app = by_alias(&hosts, "app.prod");
        assert_eq!(app.user.as_deref(), Some("deploy"));
        assert_eq!(app.proxy_jump, vec!["bastion.prod"]);
        assert_eq!(app.port, Some(2022));
        assert_eq!(app.hostname, "app.prod");
        let bastion = by_alias(&hosts, "bastion.prod");
        assert_eq!(bastion.user.as_deref(), Some("root"));
        assert!(bastion.proxy_jump.is_empty());
        assert_eq!(hosts.len(), 2, "wildcard patterns are not importable hosts");
    }

    #[test]
    fn proxy_jump_lists_and_none() {
        let cfg = "Host a\n  ProxyJump j1,user@j2:2200, j3\nHost b\n  ProxyJump none\nHost *\n  ProxyJump default-jump\n";
        let hosts = parse_str(cfg, Path::new("/"));
        assert_eq!(by_alias(&hosts, "a").proxy_jump, vec!["j1", "user@j2:2200", "j3"]);
        assert!(by_alias(&hosts, "b").proxy_jump.is_empty(), "none stops later values");
    }

    #[test]
    fn forwards_in_every_syntax() {
        let cfg = r#"
Host f
  LocalForward 8080 localhost:80
  LocalForward 127.0.0.2:5432 db.internal:5432
  LocalForward *:9000 [2001:db8::1]:9000
  LocalForward [::1]:7000 host/7001
  LocalForward 10.1.1.1/6000 [fe80::1]/6001
  LocalForward :8443 web:443
  LocalForward /tmp/local.sock /var/run/remote.sock
  RemoteForward 9090 localhost:3000
  RemoteForward 0.0.0.0:2222 localhost:22
  RemoteForward 1080
  DynamicForward 1081
  DynamicForward [::1]:1082
  DynamicForward localhost:1083
"#;
        let hosts = parse_str(cfg, Path::new("/"));
        let f = by_alias(&hosts, "f");
        let lf = |b: &str, bp: u16, d: &str, dp: u16| ForwardSpec { bind_address: b.into(), bind_port: bp, dest_host: d.into(), dest_port: dp };
        assert_eq!(
            f.local_forwards,
            vec![
                lf("127.0.0.1", 8080, "localhost", 80),
                lf("127.0.0.2", 5432, "db.internal", 5432),
                lf("0.0.0.0", 9000, "2001:db8::1", 9000),
                lf("::1", 7000, "host", 7001),
                lf("10.1.1.1", 6000, "fe80::1", 6001),
                lf("0.0.0.0", 8443, "web", 443),
            ]
        );
        assert_eq!(f.remote_forwards, vec![lf("127.0.0.1", 9090, "localhost", 3000), lf("0.0.0.0", 2222, "localhost", 22)]);
        assert_eq!(f.dynamic_forwards, vec![lf("127.0.0.1", 1081, "", 0), lf("::1", 1082, "", 0), lf("localhost", 1083, "", 0)]);
        assert!(f.unsupported.iter().any(|u| u.starts_with("LocalForward /tmp/local.sock")));
        assert!(f.unsupported.iter().any(|u| u == "RemoteForward 1080"));
    }

    #[test]
    fn quoting_equals_and_risky_options() {
        let cfg = "Host=\"quoted\"\n  HostName = \"my host.example\"\n  User 'o''k'\n  ProxyCommand ssh -W %h:%p gw\n  LocalCommand echo hi\n  PermitLocalCommand yes\n  ForwardAgent no\n  UnknownOption whatever\n  Ciphers aes128-ctr\nHost x\n  PermitLocalCommand no\n  ProxyJump gw\n  ProxyCommand nc %h %p\n";
        let hosts = parse_str(cfg, Path::new("/"));
        let q = by_alias(&hosts, "quoted");
        assert_eq!(q.hostname, "my host.example");
        assert_eq!(q.user.as_deref(), Some("ok"));
        assert_eq!(q.forward_agent, Some(false));
        assert_eq!(q.unsupported, vec!["ProxyCommand", "LocalCommand", "PermitLocalCommand"]);
        let x = by_alias(&hosts, "x");
        // ProxyJump came first, so the later ProxyCommand is ignored, like OpenSSH does.
        assert_eq!(x.proxy_jump, vec!["gw"]);
        assert!(x.unsupported.is_empty(), "{:?}", x.unsupported);
    }

    #[test]
    fn match_blocks_are_reported_not_applied() {
        let cfg = "Host m\n  User a\nMatch host m exec \"true\"\n  User evil\n  Port 1\nMatch all\n  Port 2201\nHost after\n  HostName after.example\n";
        let parsed = parse_str_full(cfg, Path::new("/"));
        assert_eq!(parsed.unsupported, vec!["Match"]);
        let m = by_alias(&parsed.hosts, "m");
        assert_eq!(m.user.as_deref(), Some("a"));
        assert_eq!(m.port, Some(2201), "Match all applies to everything");
        assert_eq!(by_alias(&parsed.hosts, "after").hostname, "after.example");
    }

    #[test]
    fn includes_with_globs_and_loops() {
        // Relative includes resolve against the config's folder (~/.ssh), not the
        // including file, as in OpenSSH.
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir_all(d.join("config.d")).unwrap();
        std::fs::write(d.join("config.d/10-work"), "Host work\n  HostName work.example\n  Include config\n").unwrap();
        std::fs::write(d.join("config.d/20-home"), "Host home\n  HostName home.example\n").unwrap();
        std::fs::write(d.join("config.d/.hidden"), "Host hidden\n").unwrap();
        std::fs::write(d.join("scoped"), "User scoped-user\n").unwrap();
        std::fs::write(
            d.join("config"),
            "Include config.d/*\nHost scopedhost\n  Include scoped\nHost other\n  HostName other.example\nInclude missing-file\n",
        )
        .unwrap();
        let parsed = parse_file_full(&d.join("config")).unwrap();
        let aliases: Vec<&str> = parsed.hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["work", "home", "scopedhost", "other"]);
        assert!(parsed.unsupported.iter().any(|u| u.starts_with("Include loop")), "{:?}", parsed.unsupported);
        assert_eq!(by_alias(&parsed.hosts, "scopedhost").user.as_deref(), Some("scoped-user"));
        assert_eq!(by_alias(&parsed.hosts, "other").user, None, "an include inside a Host block stays scoped");
        assert_eq!(by_alias(&parsed.hosts, "home").hostname, "home.example");

        // Absolute include paths work from parse_str too.
        let text = format!("Include {}/config.d/2*\n", d.display());
        let hosts = parse_str(&text, Path::new("/"));
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].alias, "home");
        assert!(parse_file(&d.join("does-not-exist")).is_err());
    }

    #[test]
    fn hosts_in_scoped_includes_nest() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("work.conf"), "Host *.work\n  User worker\nHost db.work\n  Port 5022\nHost home-box\n  User never\n").unwrap();
        std::fs::write(d.join("all.conf"), "Host shared\n  HostName shared.example\n").unwrap();
        let cfg = "Host *.work\n  Include work.conf\nHost *\n  Include all.conf\nHost home-box\n  HostName home.example\n";
        let hosts = parse_str(cfg, d);
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        // "home-box" from work.conf sits inside `Host *.work`, so only the top-level one counts.
        assert_eq!(aliases, vec!["db.work", "shared", "home-box"]);
        let db = by_alias(&hosts, "db.work");
        assert_eq!((db.user.as_deref(), db.port), (Some("worker"), Some(5022)));
        let home = by_alias(&hosts, "home-box");
        assert_eq!(home.user, None);
        assert_eq!(home.hostname, "home.example");
        assert_eq!(by_alias(&hosts, "shared").hostname, "shared.example");
    }

    #[test]
    fn self_include_terminates() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        std::fs::write(&cfg, "Include config\nInclude *\nHost a\n").unwrap();
        let parsed = parse_file_full(&cfg).unwrap();
        assert_eq!(parsed.hosts.len(), 1);
        assert!(parsed.unsupported.iter().any(|u| u.starts_with("Include loop")));
    }

    #[test]
    fn wildcard_matching() {
        assert!(wildcard_match("*.example.com", "a.b.EXAMPLE.com"));
        assert!(wildcard_match("web?", "web1"));
        assert!(!wildcard_match("web?", "web12"));
        assert!(wildcard_match("*", ""));
        assert!(wildcard_match("a*b*c", "aXXbYYc"));
        assert!(!wildcard_match("a*b*c", "aXXbYY"));
        assert!(match_pattern_list("x.prod", &["*.prod".into(), "!y.prod".into()]));
        assert!(!match_pattern_list("y.prod", &["*.prod".into(), "!y.prod".into()]));
        assert!(!match_pattern_list("y.prod", &["!y.prod".into()]));
    }

    #[test]
    fn split_args_edge_cases() {
        assert_eq!(split_args(r#"a "b c" 'd e' f\ g # comment"#), vec!["a", "b c", "d e", "f g"]);
        assert_eq!(split_args(r#""say \"hi\"" x#y"#), vec!["say \"hi\"", "x#y"]);
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(split_line("  Port=22"), Some(("port".into(), vec!["22".into()])));
        assert_eq!(split_line("Port = 22"), Some(("port".into(), vec!["22".into()])));
        assert_eq!(split_line("# just a comment"), None);
    }

    // Created with `ssh-keygen -H` from "Example.COM" and "[example.org]:2222".
    const HASHED: &str = "\
|1|adxU714uKaXHp9gZ9c0mSKGaU5c=|eIkImS7wTICuNGpPdX64uzpxORU= ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT
|1|7+A9a5TCmbuWJ+Ia8EUYa5VP3Ok=|nKrznCIcAALvPABav4bDFsP4UTc= ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOl0WgVKMFPtd549dlAB0ThEp2PvSdsl2g/diCNRz0cT
";

    #[test]
    fn hashed_known_hosts() {
        let entries = parse_known_hosts(HASHED);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|e| e.hashed.is_some()));
        assert_eq!(known_hosts_lookup(&entries, "example.com", 22).len(), 1);
        assert_eq!(known_hosts_lookup(&entries, "EXAMPLE.com", 22).len(), 1);
        assert_eq!(known_hosts_lookup(&entries, "example.com", 2222).len(), 0);
        let org = known_hosts_lookup(&entries, "example.org", 2222);
        assert_eq!(org.len(), 1);
        assert!(std::ptr::eq(org[0], &entries[1]));
        assert!(known_hosts_lookup(&entries, "example.org", 22).is_empty());
        // Our own hashing agrees with the stored value.
        let (salt, hash) = entries[0].hashed.clone().unwrap();
        assert_eq!(hash_known_host(&salt, "example.com"), hash);
    }

    #[test]
    fn plain_known_hosts_markers_and_negation() {
        let text = "\
# comment
web.example.com,10.0.0.5 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA== comment here
[git.example.com]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY=
*.corp.example,!evil.corp.example ssh-rsa AAAAB3NzaC1yc2E=
@cert-authority *.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB==
@revoked web.example.com ssh-rsa AAAAB3NzaC1yc2EAAAA=
@bogus web.example.com ssh-rsa AAAA
broken-line-with-two fields
bad.example ssh-rsa not*base64
";
        let entries = parse_known_hosts(text);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].patterns, vec!["web.example.com", "10.0.0.5"]);
        assert_eq!(entries[3].marker.as_deref(), Some("@cert-authority"));
        assert_eq!(entries[4].marker.as_deref(), Some("@revoked"));
        let web = known_hosts_lookup(&entries, "web.example.com", 22);
        assert_eq!(web.len(), 3, "plain, CA wildcard and revoked");
        assert_eq!(known_hosts_lookup(&entries, "10.0.0.5", 22).len(), 1);
        assert_eq!(known_hosts_lookup(&entries, "git.example.com", 2222).len(), 1);
        // Only the CA wildcard applies on the default port.
        let git22 = known_hosts_lookup(&entries, "git.example.com", 22);
        assert_eq!(git22.len(), 1);
        assert_eq!(git22[0].marker.as_deref(), Some("@cert-authority"));
        assert_eq!(known_hosts_lookup(&entries, "a.corp.example", 22).len(), 1);
        assert_eq!(known_hosts_lookup(&entries, "evil.corp.example", 22).len(), 0);
        assert_eq!(known_hosts_name("Host", 22), "host");
        assert_eq!(known_hosts_name("::1", 2200), "[::1]:2200");
    }

    #[test]
    fn a_proxy_command_is_flagged_even_when_the_notes_are_full() {
        // 70 unreadable forwards fill the per-host notes before ProxyCommand would be noted.
        let mut cfg = String::from("Host *\n");
        for i in 0..70 {
            cfg.push_str(&format!("  LocalForward junk{i}\n"));
        }
        cfg.push_str("  ProxyCommand nc %h %p\nHost a\n  HostName a.example\nHost b\n  ProxyCommand none\n");
        let hosts = parse_str(&cfg, Path::new("/"));
        let a = by_alias(&hosts, "a");
        assert!(a.proxy_command);
        assert!(!a.unsupported.iter().any(|u| u == "ProxyCommand"), "the notes are full");
        assert!(by_alias(&hosts, "b").proxy_command, "Host * came first, so its ProxyCommand wins");
        let c = parse_str("Host c\n  ProxyCommand none\nHost *\n  ProxyCommand nc %h %p\n", Path::new("/"));
        assert!(!c[0].proxy_command);
    }

    #[test]
    fn proxies_in_match_blocks_are_flagged() {
        let cfg = "Host corp1\n  HostName corp1.corp.example\nHost home\n  HostName home.example\nHost other\n\
Match host *.corp.example exec \"test -f /x\"\n  ProxyJump bastion\n\
Match originalhost oth* user bob\n  ProxyCommand nc %h %p\n\
Match exec \"true\"\n  ProxyJump none\n";
        let hosts = parse_str(cfg, Path::new("/"));
        assert!(by_alias(&hosts, "corp1").proxy_in_match, "matches on the final host name");
        assert!(by_alias(&hosts, "other").proxy_in_match, "matches on the alias");
        assert!(!by_alias(&hosts, "home").proxy_in_match);
        assert!(hosts.iter().all(|h| h.proxy_jump.is_empty() && !h.proxy_command), "Match blocks are still not applied");
        // A Match that can't be narrowed down may apply to anything.
        let all = parse_str("Host a\nHost b\nMatch exec \"corp-vpn-up\"\n  ProxyJump gw\n", Path::new("/"));
        assert!(all.iter().all(|h| h.proxy_in_match));
        // Inside a block nested in a Match (an Include under it) counts too.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("inner"), "Host *\n  ProxyJump gw\n").unwrap();
        let nested = parse_str(&format!("Host a\nMatch exec x\n  Include {}/inner\n", dir.path().display()), Path::new("/"));
        assert!(nested[0].proxy_in_match);
    }

    #[test]
    fn include_lines_stop_touching_the_disk_once_nothing_more_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("inc"), "User u\n").unwrap();
        for i in 0..50 {
            std::fs::write(d.join(format!("f{i}")), "").unwrap();
        }
        let mut cfg = String::new();
        for _ in 0..MAX_INCLUDED_FILES + 10 {
            cfg.push_str(&format!("Include {}/inc\n", d.display()));
        }
        for _ in 0..20_000 {
            cfg.push_str(&format!("Include {}/f*\n", d.display()));
        }
        cfg.push_str("Host a\n");
        let mut p = Parser::new(PathBuf::from("/"));
        p.parse_text(&cfg, 0, 0);
        let used = MAX_STEPS - p.steps.get();
        assert!(used <= (MAX_INCLUDED_FILES as u64 + 1) * FS_STEP_COST, "no glob ran after the limit ({used} steps)");
        let parsed = p.finish();
        assert!(parsed.unsupported.iter().any(|u| u == "Include: too many files"));
        assert_eq!(parsed.hosts.len(), 1);

        // And a glob pays for every entry it reads.
        let p = Parser::new(PathBuf::from("/"));
        assert_eq!(p.expand_include(&format!("{}/f*", d.display())).len(), 50);
        assert!(MAX_STEPS - p.steps.get() >= 51 * FS_STEP_COST);
    }

    #[test]
    fn identities_only_is_read() {
        let hosts = parse_str("Host a\n  IdentitiesOnly yes\nHost b\n  IdentitiesOnly no\nHost *\n  IdentitiesOnly yes\nHost c\n", Path::new("/"));
        assert_eq!(by_alias(&hosts, "a").identities_only, Some(true));
        assert_eq!(by_alias(&hosts, "b").identities_only, Some(false), "first value wins");
        assert_eq!(by_alias(&hosts, "c").identities_only, Some(true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn files_that_lie_about_their_size_are_bounded() {
        // /proc/self/pagemap reports 0 bytes and streams gigabytes.
        if std::fs::File::open("/proc/self/pagemap").is_err() {
            return;
        }
        assert!(parse_file(Path::new("/proc/self/pagemap")).is_err());
        let parsed = parse_str_full("Include /proc/self/pagemap\nHost after\n  HostName after.example\n", Path::new("/"));
        assert_eq!(parsed.hosts.len(), 1);
        assert!(parsed.unsupported.iter().any(|u| u.contains("too large")), "{:?}", parsed.unsupported);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_include_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let hosts = parse_str(&format!("Include {}\nHost a\n", fifo.display()), Path::new("/"));
        assert_eq!(hosts.len(), 1);
    }

    #[test]
    fn repeated_includes_are_bounded_by_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        // A shared file inside several blocks is normal and applies to each of them.
        std::fs::write(d.join("common"), "User shared\n").unwrap();
        // 3 MiB of comments: within the per-file limit, but not 10 times over.
        std::fs::write(d.join("big"), "# padding padding padding padding padding padding\n".repeat(64 * 1024)).unwrap();
        let mut cfg = String::from("Host a\n  Include common\nHost b\n  Include common\n");
        for _ in 0..10 {
            cfg.push_str("Include big\n");
        }
        cfg.push_str("Host c\n");
        std::fs::write(d.join("config"), &cfg).unwrap();
        let started = std::time::Instant::now();
        let parsed = parse_file_full(&d.join("config")).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        assert_eq!(by_alias(&parsed.hosts, "a").user.as_deref(), Some("shared"));
        assert_eq!(by_alias(&parsed.hosts, "b").user.as_deref(), Some("shared"));
        assert!(parsed.hosts.iter().any(|h| h.alias == "c"));
        assert!(parsed.unsupported.iter().any(|u| u.contains("over 8 MiB")), "{:?}", parsed.unsupported);
    }

    #[test]
    fn line_and_pattern_limits() {
        let mut cfg = format!("Host {}\n", "x".repeat(MAX_PATTERN + 1));
        cfg.push_str("Host ok\n");
        for _ in 0..MAX_LINES {
            cfg.push_str("ServerAliveInterval 30\n");
        }
        cfg.push_str("Host late\n");
        let parsed = parse_str_full(&cfg, Path::new("/"));
        assert_eq!(parsed.hosts.iter().map(|h| h.alias.as_str()).collect::<Vec<_>>(), vec!["ok"]);
        assert!(parsed.unsupported.iter().any(|u| u.contains("longer than 1 KiB")));
        assert!(parsed.unsupported.iter().any(|u| u.contains("lines")));
    }

    #[test]
    fn many_plain_hosts_stay_cheap() {
        // A big generated config: every host has its own block, plus shared wildcards.
        let mut cfg = String::from("Host *.internal\n  User ops\n");
        for i in 0..5000 {
            cfg.push_str(&format!("Host h{i}.internal\n  HostName 10.0.{}.{}\n  Port 2{i:04}\n", i / 256, i % 256));
        }
        cfg.push_str("Host *\n  ServerAliveInterval 30\n");
        let parsed = parse_str_full(&cfg, Path::new("/"));
        assert_eq!(parsed.hosts.len(), 5000, "{:?}", parsed.unsupported);
        let h = by_alias(&parsed.hosts, "h4999.internal");
        assert_eq!((h.hostname.as_str(), h.port, h.user.as_deref()), ("10.0.19.135", Some(24999), Some("ops")));
    }

    #[test]
    fn crafted_patterns_run_out_of_budget_instead_of_hanging() {
        // `*aaa…ab` against long names of 'a' makes the matcher quadratic per name.
        let wild = format!("*{}b", "a".repeat(1000));
        let mut cfg = format!("Host {wild}\n  User x\n");
        for i in 0..2000 {
            cfg.push_str(&format!("Host {}{i}\n", "a".repeat(1000)));
        }
        let started = std::time::Instant::now();
        let parsed = parse_str_full(&cfg, Path::new("/"));
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
        assert!(parsed.hosts.len() < 2000);
        assert!(parsed.unsupported.iter().any(|u| u.contains("too complex")), "{:?}", parsed.unsupported);
    }
}
