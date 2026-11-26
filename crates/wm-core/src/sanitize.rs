//! Defensive helpers for data that comes from servers or the clipboard.

/// True when `name` (from a server) is a single, plain path component that is safe to
/// create locally: no separators, no `..`, no NUL, no drive letters, no Windows device
/// names, no NTFS stream syntax.
pub fn is_safe_component(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.contains(['/', '\\', '\0', ':']) {
        return false;
    }
    if name.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4",
        "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    !RESERVED.contains(&stem.as_str())
}

/// Characters that can make a name look like something else (bidi overrides, zero-width
/// characters, controls). Returns the escaped display form and whether anything was escaped.
pub fn display_name(name: &str) -> (String, bool) {
    let mut out = String::with_capacity(name.len());
    let mut suspicious = false;
    for c in name.chars() {
        let cp = c as u32;
        let bad = cp < 0x20
            || cp == 0x7f
            || (0x80..0xa0).contains(&cp)
            || (0x200b..=0x200f).contains(&cp)
            || (0x202a..=0x202e).contains(&cp)
            || (0x2066..=0x2069).contains(&cp)
            || cp == 0xfeff;
        if bad {
            suspicious = true;
            out.push_str(&format!("\\u{{{cp:x}}}"));
        } else {
            out.push(c);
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
    fn run(shell: &str, script: &str) -> Option<Vec<u8>> {
        let out = std::process::Command::new(shell).arg("-c").arg(script).output().ok()?;
        assert!(out.status.success(), "{shell} -c {script:?}: {}", String::from_utf8_lossy(&out.stderr));
        Some(out.stdout)
    }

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
        for ok in ["file.txt", ".bashrc", "my dir", "naïve", "a..b", "console.log"] {
            assert!(is_safe_component(ok), "{ok:?}");
        }
    }

    #[test]
    fn bidi_is_escaped() {
        let (s, bad) = display_name("invoice\u{202e}fdp.exe");
        assert!(bad);
        assert!(s.contains("\\u{202e}"));
        assert_eq!(display_name("plain.txt"), ("plain.txt".into(), false));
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
