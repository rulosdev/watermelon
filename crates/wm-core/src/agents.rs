//! Detects AI coding agents running in local terminals.
//!
//! Each terminal tab gives the pid of its shell. The detector walks that process tree
//! and recognizes agent CLIs by executable name or command line, including the common
//! case of an interpreter running the agent (`node …/claude-code/cli.js`,
//! `python -m aider`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;

use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedAgent {
    pub root_pid: u32,
    pub pid: u32,
    pub kind: String,
    pub display_name: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub cwd: Option<String>,
}

/// (kind, display name, executable names, package path fragments)
const AGENTS: &[(&str, &str, &[&str], &[&str])] = &[
    ("claude", "Claude Code", &["claude", "claude-code"], &["@anthropic-ai/claude-code", "/claude-code/"]),
    ("codex", "Codex", &["codex"], &["@openai/codex", "/codex-cli/"]),
    ("gemini", "Gemini CLI", &["gemini", "gemini-cli"], &["@google/gemini-cli"]),
    ("aider", "Aider", &["aider"], &["aider-chat", "/aider/"]),
    ("opencode", "OpenCode", &["opencode"], &["opencode-ai", "/opencode/"]),
    ("cursor", "Cursor Agent", &["cursor-agent"], &["/cursor-agent/"]),
    ("amp", "Amp", &["amp"], &["@sourcegraph/amp"]),
    ("qwen", "Qwen Code", &["qwen", "qwen-code"], &["@qwen-code/qwen-code"]),
    ("goose", "Goose", &["goose"], &[]),
];

/// Programs that run an agent given as a script or module argument.
const INTERPRETERS: &[&str] =
    &["node", "nodejs", "bun", "deno", "python", "python3", "pypy3", "uv", "uvx", "pipx", "npx", "pnpm", "bunx", "tsx"];

/// Subcommands of launchers that come before the program they start.
const LAUNCHER_WORDS: &[&str] = &["run", "x", "exec", "dlx", "tool"];

/// Classifies one process from its name, executable path and argv.
/// Returns (kind, display name).
pub fn classify(name: &str, exe: Option<&str>, argv: &[String]) -> Option<(&'static str, &'static str)> {
    let mut candidates: Vec<String> = Vec::new();
    candidates.push(name.to_string());
    if let Some(a0) = argv.first() {
        candidates.push(a0.clone());
    }
    if let Some(e) = exe {
        candidates.push(e.to_string());
    }
    for c in &candidates {
        if let Some(found) = by_program_name(&normalize(c)) {
            return Some(found);
        }
    }
    let is_interpreter = candidates.iter().any(|c| {
        let n = normalize(c);
        INTERPRETERS.contains(&n.as_str()) || n.starts_with("python3.")
    });
    if !is_interpreter {
        return None;
    }
    // `python -m aider`, `uvx aider-chat`, `node /usr/lib/node_modules/@openai/codex/bin/codex.js`
    let mut args = argv.iter().skip(1);
    while let Some(a) = args.next() {
        if a == "-m" {
            if let Some(module) = args.next()
                && let Some(found) = by_program_name(&normalize(module))
            {
                return Some(found);
            }
            continue;
        }
        // Options and launcher subcommands (`uv tool run x`, `deno run -A x`, `pnpm dlx x`).
        if a.starts_with('-') || LAUNCHER_WORDS.contains(&a.as_str()) {
            continue;
        }
        let lower = a.replace('\\', "/").to_ascii_lowercase();
        for (kind, display, _, fragments) in AGENTS {
            if fragments.iter().any(|f| lower.contains(f)) {
                return Some((kind, display));
            }
        }
        let base = normalize(a);
        if let Some(found) = by_program_name(&base) {
            return Some(found);
        }
        if base == "aider-chat" {
            return Some(("aider", "Aider"));
        }
        // Only the first positional argument (the script or package) names the program.
        break;
    }
    None
}

fn by_program_name(base: &str) -> Option<(&'static str, &'static str)> {
    AGENTS.iter().find(|(_, _, names, _)| names.contains(&base)).map(|(k, d, _, _)| (*k, *d))
}

/// Lowercase file name without directories and common script/binary extensions.
fn normalize(s: &str) -> String {
    let s = s.replace('\\', "/");
    let base = s.rsplit('/').next().unwrap_or(&s).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".js", ".mjs", ".cjs", ".py", ".ts"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

pub struct AgentDetector {
    /// Kept between scans: per-process CPU% is a delta between two refreshes.
    system: System,
}

impl AgentDetector {
    pub fn new() -> Self {
        AgentDetector { system: System::new() }
    }

    /// Looks for known agent processes in the process trees rooted at `roots`.
    /// For every agent found, only the topmost process of that kind is reported (an
    /// npm wrapper and the native binary it starts count once); CPU and memory are summed
    /// over its subtree, which includes the tools it runs. CPU% is 0 on the first scan.
    pub fn scan(&mut self, roots: &[u32]) -> Vec<DetectedAgent> {
        // Cheap pass over every process for the tree shape, CPU and memory...
        self.system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory());
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (pid, p) in self.system.processes() {
            if p.thread_kind().is_some() {
                continue;
            }
            if let Some(parent) = p.parent() {
                children.entry(parent).or_default().push(*pid);
            }
        }
        for list in children.values_mut() {
            list.sort();
        }
        // ...then command lines, executables and cwd only for the trees we watch, always
        // re-read because a process can exec another program under the same pid.
        let mut tree: Vec<Pid> = Vec::new();
        let mut seen: HashSet<Pid> = HashSet::new();
        let mut stack: Vec<Pid> = roots.iter().map(|r| Pid::from_u32(*r)).collect();
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) || !self.system.processes().contains_key(&pid) {
                continue;
            }
            tree.push(pid);
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        if tree.is_empty() {
            return Vec::new();
        }
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&tree),
            false,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always).with_exe(UpdateKind::Always).with_cwd(UpdateKind::Always),
        );
        let procs = self.system.processes();

        let mut out = Vec::new();
        let mut reported: HashSet<Pid> = HashSet::new();
        for &root in roots {
            let root_pid = Pid::from_u32(root);
            if !procs.contains_key(&root_pid) {
                continue;
            }
            // Depth-first, carrying the kind of the nearest agent ancestor.
            let mut stack: Vec<(Pid, Option<&'static str>)> = vec![(root_pid, None)];
            let mut visited: HashSet<Pid> = HashSet::new();
            while let Some((pid, inside)) = stack.pop() {
                if !visited.insert(pid) {
                    continue;
                }
                let Some(p) = procs.get(&pid) else { continue };
                let argv: Vec<String> = p.cmd().iter().map(os_to_string).collect();
                let exe = p.exe().map(|e| e.to_string_lossy().into_owned());
                let name = p.name().to_string_lossy();
                let mut here = inside;
                if let Some((kind, display)) = classify(&name, exe.as_deref(), &argv)
                    && inside != Some(kind)
                    && reported.insert(pid)
                {
                    let (cpu, mem) = subtree_usage(&self.system, &children, pid);
                    out.push(DetectedAgent {
                        root_pid: root,
                        pid: pid.as_u32(),
                        kind: kind.to_string(),
                        display_name: display.to_string(),
                        cpu_percent: cpu,
                        memory_bytes: mem,
                        cwd: p.cwd().map(path_string),
                    });
                    here = Some(kind);
                }
                if let Some(kids) = children.get(&pid) {
                    for k in kids.iter().rev() {
                        stack.push((*k, here));
                    }
                }
            }
        }
        out
    }
}

fn subtree_usage(system: &System, children: &HashMap<Pid, Vec<Pid>>, top: Pid) -> (f32, u64) {
    let mut cpu = 0.0f32;
    let mut mem = 0u64;
    let mut stack = vec![top];
    let mut seen = HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(p) = system.process(pid) {
            cpu += p.cpu_usage();
            mem = mem.saturating_add(p.memory());
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids.iter().copied());
        }
    }
    (cpu, mem)
}

fn os_to_string(s: &OsString) -> String {
    s.to_string_lossy().into_owned()
}

fn path_string(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl Default for AgentDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn native_binaries() {
        assert_eq!(classify("claude", Some("/home/me/.local/share/claude/versions/2.1.3"), &argv(&["claude"])), Some(("claude", "Claude Code")));
        // A versioned binary started through a "claude" symlink.
        assert_eq!(
            classify("2.1.3", Some("/home/me/.local/share/claude/versions/2.1.3"), &argv(&["claude", "--resume"])).map(|x| x.0),
            Some("claude")
        );
        assert_eq!(classify("codex", None, &argv(&["/usr/local/bin/codex", "exec"])).map(|x| x.0), Some("codex"));
        assert_eq!(classify("cursor-agent", None, &argv(&["cursor-agent"])).map(|x| x.1), Some("Cursor Agent"));
        assert_eq!(classify("goose", None, &argv(&["goose", "session"])).map(|x| x.0), Some("goose"));
        assert_eq!(classify("opencode", None, &[]).map(|x| x.0), Some("opencode"));
        assert_eq!(classify("qwen", None, &argv(&["qwen"])).map(|x| x.0), Some("qwen"));
        assert_eq!(classify("amp", None, &argv(&["amp"])).map(|x| x.0), Some("amp"));
        assert_eq!(classify("gemini.exe", None, &argv(&["C:\\tools\\gemini.exe"])).map(|x| x.0), Some("gemini"));
    }

    #[test]
    fn interpreters_running_agents() {
        let node = |args: &[&str]| classify("node", Some("/usr/bin/node"), &argv(args)).map(|x| x.0);
        assert_eq!(node(&["node", "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"]), Some("claude"));
        assert_eq!(node(&["node", "--no-warnings", "/opt/n/lib/node_modules/@openai/codex/bin/codex.js", "--full-auto"]), Some("codex"));
        assert_eq!(node(&["node", "/home/me/.npm-global/bin/gemini"]), Some("gemini"));
        assert_eq!(node(&["node", "/x/node_modules/@qwen-code/qwen-code/dist/index.js"]), Some("qwen"));
        assert_eq!(node(&["node", "/x/node_modules/@sourcegraph/amp/dist/main.js"]), Some("amp"));
        assert_eq!(node(&["node", "server.js", "claude"]), None, "only the script names the program");
        assert_eq!(node(&["node", "/srv/app/index.js"]), None);
        let py = |name: &str, args: &[&str]| classify(name, None, &argv(args)).map(|x| x.0);
        assert_eq!(py("python3", &["python3", "/home/me/.local/bin/aider", "--model", "x"]), Some("aider"));
        assert_eq!(py("python3.12", &["python3.12", "-m", "aider"]), Some("aider"));
        assert_eq!(py("python", &["python", "-u", "-m", "http.server"]), None);
        assert_eq!(py("uv", &["uv", "tool", "run", "aider"]), Some("aider"));
        assert_eq!(py("deno", &["deno", "run", "-A", "npm:@anthropic-ai/claude-code"]), Some("claude"));
        assert_eq!(py("npx", &["npx", "-y", "@google/gemini-cli"]), Some("gemini"));
        assert_eq!(py("uvx", &["uvx", "aider-chat"]), Some("aider"));
        assert_eq!(py("bun", &["bun", "/home/me/.bun/bin/opencode"]), Some("opencode"));
    }

    #[test]
    fn unrelated_processes() {
        for (name, args) in [
            ("bash", &["bash", "-l"][..]),
            ("vim", &["vim", "claude.md"]),
            ("cargo", &["cargo", "build"]),
            ("ssh", &["ssh", "codex.example.com"]),
        ] {
            assert_eq!(classify(name, None, &argv(args)), None, "{name}");
        }
    }

    #[test]
    fn scan_own_tree() {
        let mut d = AgentDetector::new();
        let me = std::process::id();
        let first = d.scan(&[me]);
        let second = d.scan(&[me, 999_999_999]);
        // The test runner is not an agent, and unknown roots are ignored.
        assert!(first.iter().all(|a| a.root_pid == me));
        assert_eq!(first.len(), second.len());
    }

    #[cfg(unix)]
    #[test]
    fn scan_finds_a_child_agent() {
        // A child whose argv[0] is "claude": exec -a renames it without needing the real tool.
        let Ok(mut child) = std::process::Command::new("bash").args(["-c", "exec -a claude sleep 5"]).spawn() else { return };
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut d = AgentDetector::new();
        let found = d.scan(&[std::process::id()]);
        let _ = child.kill();
        let _ = child.wait();
        let agent = found.iter().find(|a| a.pid == child.id()).unwrap_or_else(|| panic!("{found:?}"));
        assert_eq!(agent.kind, "claude");
        assert_eq!(agent.display_name, "Claude Code");
        assert_eq!(agent.root_pid, std::process::id());
        assert!(agent.memory_bytes > 0);
        assert!(agent.cwd.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn scan_sees_exec_in_place() {
        // The same pid is a plain shell at first and an agent after `exec`.
        let Ok(mut child) = std::process::Command::new("bash").args(["-c", "sleep 0.6; exec -a gemini sleep 5"]).spawn() else { return };
        std::thread::sleep(std::time::Duration::from_millis(150));
        let mut d = AgentDetector::new();
        let before = d.scan(&[child.id()]);
        std::thread::sleep(std::time::Duration::from_millis(900));
        let after = d.scan(&[child.id()]);
        let _ = child.kill();
        let _ = child.wait();
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!((after[0].pid, after[0].kind.as_str()), (child.id(), "gemini"));
    }
}
