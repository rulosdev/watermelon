//! Defensive helpers for data that comes from servers or the clipboard.

use std::sync::OnceLock;

/// Inclusive code point ranges of the characters that can disguise a name: controls, bidi
/// overrides and isolates, zero-width and other invisible characters. The list lives in
/// `unsafe_chars.json`, which the UI reads too (`SftpFiles.ts`), so both sides refuse and
/// escape exactly the same characters.
fn unsafe_ranges() -> &'static [(u32, u32)] {
    &lists().0
}

/// Characters that are fine in a name but still shown escaped: the zero-width joiner and
/// non-joiner belong in Persian, Indic and emoji names (`display_only` in the file).
fn display_only_ranges() -> &'static [(u32, u32)] {
    &lists().1
}

#[allow(clippy::type_complexity)]
fn lists() -> &'static (Vec<(u32, u32)>, Vec<(u32, u32)>) {
    static LISTS: OnceLock<(Vec<(u32, u32)>, Vec<(u32, u32)>)> = OnceLock::new();
    LISTS.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct Lists {
            ranges: Vec<(String, String, String)>,
            #[serde(default)]
            display_only: Vec<(String, String, String)>,
        }
        // Compiled in, and checked by a test: a broken file can't ship.
        let l: Lists = serde_json::from_str(include_str!("unsafe_chars.json")).expect("unsafe_chars.json is valid JSON");
        let hex = |s: &str| u32::from_str_radix(s, 16).expect("unsafe_chars.json holds hex code points");
        let ranges = |v: &[(String, String, String)]| v.iter().map(|(from, to, _)| (hex(from), hex(to))).collect();
        (ranges(&l.ranges), ranges(&l.display_only))
    })
}

fn in_ranges(r: &[(u32, u32)], c: char) -> bool {
    let cp = c as u32;
    r.iter().any(|&(from, to)| (from..=to).contains(&cp))
}

/// True for a character from the shared unsafe list (see [`unsafe_ranges`]): a name
/// with one is never created.
pub fn is_unsafe_char(c: char) -> bool {
    in_ranges(unsafe_ranges(), c)
}

/// True for a character shown escaped: the unsafe ones and the display-only ones.
fn is_escaped_char(c: char) -> bool {
    is_unsafe_char(c) || in_ranges(display_only_ranges(), c)
}

/// True for a name no honest directory listing contains: empty, `.`, `..`, or with a `/`
/// or NUL in it. A server that sends one is trying to make us write outside the
/// destination, so the whole operation stops (other unsafe names are only skipped).
pub fn is_traversal(name: &str) -> bool {
    name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0'])
}

/// True when `name` (from a server) is a single, plain path component that is safe to
/// create locally: no separators, no `..`, no NUL, no drive letters, no Windows device
/// names, no NTFS stream syntax, and none of the characters that disguise names
/// (controls, bidi, invisible characters: see [`is_unsafe_char`]).
pub fn is_safe_component(name: &str) -> bool {
    if is_traversal(name) {
        return false;
    }
    if name.contains(['\\', ':']) {
        return false;
    }
    if name.chars().any(is_unsafe_char) {
        return false;
    }
    // Windows drops trailing dots and spaces ("a.bat." is saved as "a.bat") and refuses
    // these characters.
    #[cfg(windows)]
    if name.ends_with(['.', ' ']) || name.contains(['<', '>', '"', '|', '?', '*']) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4",
        "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    !RESERVED.contains(&stem.as_str())
}

/// Escapes the characters that can make a name look like something else (see
/// [`is_unsafe_char`], plus the display-only joiners) as `\u{202E}`, the same form the
/// UI's `shownName` uses. Returns the display form and whether anything was escaped.
pub fn display_name(name: &str) -> (String, bool) {
    let mut out = String::with_capacity(name.len());
    let mut suspicious = false;
    for c in name.chars() {
        if is_escaped_char(c) {
            suspicious = true;
            out.push_str(&format!("\\u{{{:04X}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    (out, suspicious)
}

/// [`display_name`] for a name in raw bytes: bytes that aren't valid UTF-8 are shown as
/// `\x{E9}` instead of turning into U+FFFD, so a lossy name is visibly flagged (and two
/// different raw names never look the same). The flag is set for those too.
pub fn display_raw_name(raw: &[u8]) -> (String, bool) {
    let mut out = String::with_capacity(raw.len());
    let mut suspicious = false;
    for chunk in raw.utf8_chunks() {
        let (shown, bad) = display_name(chunk.valid());
        out.push_str(&shown);
        suspicious |= bad;
        for b in chunk.invalid() {
            suspicious = true;
            out.push_str(&format!("\\x{{{b:02X}}}"));
        }
    }
    (out, suspicious)
}

/// Removes ESC and other C0/C1 controls from pasted text (keeps tab, newline, CR), so a
/// payload cannot break out of bracketed paste (`ESC[201~`) or inject sequences.
pub fn sanitize_paste(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            let cp = c as u32;
            c == '\t' || c == '\n' || c == '\r' || !(cp < 0x20 || cp == 0x7f || (0x80..0xa0).contains(&cp))
        })
        .collect()
}

/// Quotes a string as one word for POSIX sh *and* fish (the login shell runs the outer
/// layer of every remote command): single quotes, with `'` and `\` written as `"'"` and
/// `"\\"` between them. fish treats `\'` and `\\` inside single quotes as escapes and sh
/// doesn't, so a backslash never appears inside the single quotes. Layers nest: quoting
/// an already quoted command again stays exact in both shells.
pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' => out.push_str("'\"'\"'"),
            '\\' => out.push_str("'\"\\\\\"'"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// `ls -l` style permission string.
pub fn perm_string(mode: u32, kind: &str) -> String {
    let t = match kind {
        "dir" => 'd',
        "symlink" => 'l',
        "file" => '-',
        _ => '?',
    };
    let mut s = String::with_capacity(10);
    s.push(t);
    let bits = [(0o400, 'r'), (0o200, 'w'), (0o100, 'x'), (0o040, 'r'), (0o020, 'w'), (0o010, 'x'), (0o004, 'r'), (0o002, 'w'), (0o001, 'x')];
    for (i, (bit, ch)) in bits.iter().enumerate() {
        let set = mode & bit != 0;
        let special = match i {
            2 => mode & 0o4000 != 0,
            5 => mode & 0o2000 != 0,
            8 => mode & 0o1000 != 0,
            _ => false,
        };
        let c = match (set, special, i) {
            (true, true, 8) => 't',
            (false, true, 8) => 'T',
            (true, true, _) => 's',
            (false, true, _) => 'S',
            (true, false, _) => *ch,
            (false, false, _) => '-',
        };
        s.push(c);
    }
    s
}

pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        return name.to_string();
    }
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

pub fn parent_remote(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((p, _)) => p.to_string(),
    }
}

pub fn file_name_remote(path: &str) -> &str {
    let t = path.trim_end_matches('/');
    t.rsplit_once('/').map(|(_, n)| n).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` with `shell -c` and returns stdout (None when the shell isn't installed).
    #[cfg(unix)]
    fn run(shell: &str, script: &str) -> Option<Vec<u8>> {
        let out = std::process::Command::new(shell).arg("-c").arg(script).output().ok()?;
        assert!(out.status.success(), "{shell} -c {script:?}: {}", String::from_utf8_lossy(&out.stderr));
        Some(out.stdout)
    }

    #[cfg(unix)]
    #[test]
    fn quoting_is_exact_in_sh_and_fish_at_every_layer() {
        let names = [
            "plain",
            "it's",
            r"back\slash",
            "trailing\\",
            r"\'",
            "a;touch X;#",
            "$HOME `id` $(id) \"dq\" !bang",
            "two  spaces\tand tab",
            "new\nline\n",
            "'",
            "\\\\",
            "",
            "naïve ✓ {x} [y] (z) *?",
            "-n",
        ];
        let mut shells = 0;
        for outer in ["sh", "fish"] {
            if std::process::Command::new(outer).arg("-c").arg("true").output().is_err() {
                continue;
            }
            shells += 1;
            for name in names {
                // one layer, as a login shell parses it
                let one = format!("printf %s {}", shell_quote(name));
                assert_eq!(run(outer, &one).unwrap(), name.as_bytes(), "{outer}, one layer: {name:?}");
                // exec_sh: the login shell runs `sh -c <script>`
                let two = format!("sh -c {}", shell_quote(&one));
                assert_eq!(run(outer, &two).unwrap(), name.as_bytes(), "{outer}, exec_sh: {name:?}");
                // sudo_exec: `sh -c 'sudo … sh -c <cmd>'` (without sudo here)
                let three = format!("sh -c {}", shell_quote(&format!("env sh -c {}", shell_quote(&one))));
                assert_eq!(run(outer, &three).unwrap(), name.as_bytes(), "{outer}, sudo layer: {name:?}");
            }
        }
        assert!(shells > 0);
    }

    #[test]
    fn unsafe_names() {
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "C:", "x:stream", "nul", "CON.txt", "lpt1", "a\u{1}b"] {
            assert!(!is_safe_component(bad), "{bad:?}");
        }
        // DEL, C1, bidi, zero-width and the other invisible characters
        for bad in [
            "a\u{7f}", "a\u{85}b", "a\u{9f}", "invoice\u{202e}fdp.exe", "a\u{2066}b", "a\u{2069}", "a\u{61c}b", "a\u{200b}b", "a\u{200e}b",
            "a\u{200f}", "a\u{2060}", "a\u{2064}", "\u{feff}a", "a\u{ad}b", "a\u{2028}b", "a\u{3164}", "a\u{e0041}",
        ] {
            assert!(!is_safe_component(bad), "{bad:?}");
        }
        for ok in ["file.txt", ".bashrc", "my dir", "naïve", "a..b", "console.log", "日本語.txt", "emoji ❤\u{fe0f}.png", "-rf"] {
            assert!(is_safe_component(ok), "{ok:?}");
        }
        // ZWNJ in Persian, ZWJ in emoji sequences: allowed, but shown escaped
        for ok in ["می\u{200c}خواهم.txt", "family 👨\u{200d}👩\u{200d}👧.jpg"] {
            assert!(is_safe_component(ok), "{ok:?}");
            assert!(display_name(ok).1, "{ok:?} is still flagged when shown");
        }
        assert_eq!(display_name("a\u{200d}b").0, "a\\u{200D}b");
        for t in ["", ".", "..", "a/b", "../x", "a\0b"] {
            assert!(is_traversal(t), "{t:?}");
        }
        for t in ["a\\b", "a:b", "a\u{202e}b", "..a", "a.."] {
            assert!(!is_traversal(t), "{t:?}");
        }
    }

    #[test]
    fn bidi_is_escaped() {
        let (s, bad) = display_name("invoice\u{202e}fdp.exe");
        assert!(bad);
        assert_eq!(s, "invoice\\u{202E}fdp.exe");
        assert_eq!(display_name("tag\u{e0041}").0, "tag\\u{E0041}");
        assert_eq!(display_name("bell\u{7}").0, "bell\\u{0007}");
        assert_eq!(display_name("plain.txt"), ("plain.txt".into(), false));
        // raw names: invalid UTF-8 is shown byte by byte, and flagged
        assert_eq!(display_raw_name(b"caf\xe9.txt"), ("caf\\x{E9}.txt".into(), true));
        assert_eq!(display_raw_name("a\u{202e}b".as_bytes()), ("a\\u{202E}b".into(), true));
        assert_eq!(display_raw_name("naïve".as_bytes()), ("naïve".into(), false));
    }

    #[test]
    fn the_unsafe_list_is_shared_with_the_ui() {
        let r = unsafe_ranges();
        assert!(r.iter().all(|&(a, b)| a <= b && b <= 0x10ffff), "ranges are ordered code points");
        // the ranges the audit requires
        for cp in [0x00, 0x1f, 0x7f, 0x80, 0x9f, 0x61c, 0x200b, 0x200f, 0x202a, 0x202e, 0x2060, 0x2064, 0x2066, 0x2069, 0xfeff] {
            assert!(is_unsafe_char(char::from_u32(cp).unwrap()), "{cp:x}");
        }
        // emoji variation selectors stay allowed, so emoji names keep working; so do the
        // joiners, which are only escaped for display
        assert!(!is_unsafe_char('\u{fe0f}'));
        assert!(!is_unsafe_char('\u{200c}') && !is_unsafe_char('\u{200d}'));
        assert!(is_escaped_char('\u{200c}') && is_escaped_char('\u{200d}'));
        assert!(display_only_ranges().iter().all(|&(a, b)| a <= b));
        // the UI builds its pattern from the same file
        let ts = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/sections/parts/SftpFiles.ts")).unwrap();
        assert!(ts.contains("crates/wm-core/src/unsafe_chars.json?raw"), "SftpFiles.ts reads unsafe_chars.json");
        assert!(ts.contains("display_only"), "and escapes the display-only joiners too");
    }

    #[test]
    fn paste_strips_escape() {
        assert_eq!(sanitize_paste("ls\x1b[201~; rm -rf /\n"), "ls[201~; rm -rf /\n");
        assert_eq!(sanitize_paste("a\tb\r\n"), "a\tb\r\n");
    }

    #[test]
    fn quoting_and_paths() {
        assert_eq!(shell_quote("it's"), r#"'it'"'"'s'"#);
        assert_eq!(shell_quote(r"a\b"), r#"'a'"\\"'b'"#);
        assert_eq!(shell_quote(""), "''");
        assert_eq!(perm_string(0o755, "dir"), "drwxr-xr-x");
        assert_eq!(perm_string(0o4755, "file"), "-rwsr-xr-x");
        assert_eq!(perm_string(0o1777, "dir"), "drwxrwxrwt");
        assert_eq!(join_remote("/srv", "api"), "/srv/api");
        assert_eq!(join_remote("/", "etc"), "/etc");
        assert_eq!(parent_remote("/srv/api/"), "/srv");
        assert_eq!(parent_remote("/srv"), "/");
        assert_eq!(file_name_remote("/srv/api/x.txt"), "x.txt");
    }
}
