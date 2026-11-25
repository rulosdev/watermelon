//! SSH key management: generate, decode/encode, fingerprints, randomart, disk scan,
//! authorized_keys install/remove commands.

use std::collections::HashSet;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::{KeypairData, RsaKeypair};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::ssh_key::rand_core::{TryCryptoRng, TryRng};
use russh::keys::ssh_key::{Algorithm, EcdsaCurve, HashAlg, LineEnding, PublicKey};
use serde::Serialize;
use sha2::Digest;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::model::KeyRecord;
use crate::sanitize::shell_quote;

/// Files larger than this are never considered when scanning for keys.
const MAX_KEY_FILE: u64 = 64 * 1024;

/// The operating system's CSPRNG, in the shape the key library expects.
struct OsRng;

impl TryRng for OsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> std::result::Result<u32, Infallible> {
        Ok(u32::from_le_bytes(crate::crypto::random_bytes::<4>()))
    }

    fn try_next_u64(&mut self) -> std::result::Result<u64, Infallible> {
        Ok(u64::from_le_bytes(crate::crypto::random_bytes::<8>()))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> std::result::Result<(), Infallible> {
        getrandom::fill(dst).expect("the OS random number generator failed");
        Ok(())
    }
}

impl TryCryptoRng for OsRng {}

/// Supported algorithms: "ed25519", "ecdsa-p256", "ecdsa-p384", "ecdsa-p521", "rsa-3072", "rsa-4096".
pub fn generate(algorithm: &str, comment: &str) -> Result<PrivateKey> {
    let mut rng = OsRng;
    let mut key = match algorithm.trim().to_ascii_lowercase().as_str() {
        "ed25519" | "ssh-ed25519" => PrivateKey::random(&mut rng, Algorithm::Ed25519)?,
        "ecdsa-p256" | "ecdsa" => PrivateKey::random(&mut rng, Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 })?,
        "ecdsa-p384" => PrivateKey::random(&mut rng, Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 })?,
        "ecdsa-p521" => PrivateKey::random(&mut rng, Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 })?,
        "rsa-3072" | "rsa" => PrivateKey::new(KeypairData::from(RsaKeypair::random(&mut rng, 3072)?), "")?,
        "rsa-4096" => PrivateKey::new(KeypairData::from(RsaKeypair::random(&mut rng, 4096)?), "")?,
        other => return Err(Error::Invalid(format!("unsupported key algorithm {other:?}"))),
    };
    key.set_comment(clean_comment(comment));
    Ok(key)
}

/// OpenSSH private key PEM, encrypted when `passphrase` is Some and non-empty.
pub fn encode_openssh(key: &PrivateKey, passphrase: Option<&str>) -> Result<Zeroizing<String>> {
    if key.is_encrypted() {
        return Err(Error::Key("the key is still encrypted".into()));
    }
    match passphrase.filter(|p| !p.is_empty()) {
        Some(pass) => {
            let encrypted = key.encrypt(&mut OsRng, pass.as_bytes())?;
            Ok(encrypted.to_openssh(LineEnding::LF)?)
        }
        None => Ok(key.to_openssh(LineEnding::LF)?),
    }
}

/// Decodes OpenSSH, PEM (PKCS#1/PKCS#8/SEC1) and PuTTY .ppk private keys.
pub fn decode(text: &str, passphrase: Option<&str>) -> Result<PrivateKey> {
    let normalized = normalize_key_text(text);
    let pass = passphrase.filter(|p| !p.is_empty());
    match russh::keys::decode_secret_key(&normalized, pass) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(Error::Key("the key is protected by a passphrase".into())),
        Err(e) if pass.is_some() && needs_passphrase(&normalized) => Err(Error::Key(format!("wrong passphrase or unreadable key ({e})"))),
        Err(e) => Err(e.into()),
    }
}

/// Strips a BOM, surrounding blank space and per-line indentation (keys pasted from
/// documents often carry them) and normalizes line endings.
fn normalize_key_text(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() && out.is_empty() {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push('\n');
    out
}

/// True when the key text is encrypted and needs a passphrase to decode.
pub fn needs_passphrase(text: &str) -> bool {
    let text = normalize_key_text(text);
    let first = text.lines().next().unwrap_or("");
    if first.starts_with("PuTTY-User-Key-File-") {
        return text.lines().find_map(|l| l.strip_prefix("Encryption:")).map(|v| !v.trim().eq_ignore_ascii_case("none")).unwrap_or(false);
    }
    if text.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        return PrivateKey::from_openssh(text.as_bytes()).map(|k| k.is_encrypted()).unwrap_or(false);
    }
    if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return true;
    }
    text.lines().any(|l| l.starts_with("Proc-Type:") && l.contains("ENCRYPTED"))
}

/// One OpenSSH public key line: "<alg> <base64> <comment>".
pub fn public_line(key: &PrivateKey) -> String {
    let mut public = key.public_key().clone();
    public.set_comment(clean_comment(key.comment().as_str_lossy()));
    public.to_openssh().unwrap_or_default().trim_end().to_string()
}

/// Builds a vault record (new id, timestamps now) for `key`.
pub fn record_for(key: &PrivateKey, name: &str, has_passphrase: bool, source_path: Option<String>) -> KeyRecord {
    let now = crate::model::now_ms();
    let public = key.public_key();
    KeyRecord {
        id: crate::model::new_id(),
        name: name.to_string(),
        algorithm: public.algorithm().as_str().to_string(),
        bits: key_bits(public.key_data()),
        comment: clean_comment(key.comment().as_str_lossy()),
        public_key: public_line(key),
        fingerprint: public.fingerprint(HashAlg::Sha256).to_string(),
        has_passphrase,
        source_path,
        created_at: now,
        updated_at: now,
    }
}

/// Size in bits of the key, as `ssh-keygen -l` reports it.
fn key_bits(data: &KeyData) -> Option<u32> {
    if let Some(rsa) = data.rsa() {
        return Some(rsa.key_size());
    }
    if let Some(ec) = data.ecdsa() {
        return Some(curve_bits(ec.curve()));
    }
    if data.is_ed25519() || data.is_sk_ed25519() || data.is_sk_ecdsa_p256() {
        return Some(256);
    }
    if let Some(dsa) = data.dsa() {
        let p = dsa.p().as_positive_bytes().unwrap_or(dsa.p().as_bytes());
        return Some(bit_length(p));
    }
    None
}

fn curve_bits(curve: EcdsaCurve) -> u32 {
    match curve {
        EcdsaCurve::NistP256 => 256,
        EcdsaCurve::NistP384 => 384,
        EcdsaCurve::NistP521 => 521,
    }
}

fn bit_length(be: &[u8]) -> u32 {
    let mut bytes = be;
    while let [0, rest @ ..] = bytes {
        bytes = rest;
    }
    match bytes.first() {
        Some(b) => (bytes.len() as u32 - 1) * 8 + (8 - b.leading_zeros()),
        None => 0,
    }
}

/// Comments end up in shell commands and single-line files: no control characters.
fn clean_comment(comment: &str) -> String {
    comment.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

/// "Ed25519", "ECDSA P-256", "RSA 4096", "Ed25519 · FIDO2"...
pub fn label(record: &KeyRecord) -> String {
    let alg = record.algorithm.as_str();
    let ecdsa = |curve: &str| format!("ECDSA P-{curve}");
    match alg {
        "ssh-ed25519" => "Ed25519".into(),
        "sk-ssh-ed25519@openssh.com" => "Ed25519 · FIDO2".into(),
        "ecdsa-sha2-nistp256" => ecdsa("256"),
        "ecdsa-sha2-nistp384" => ecdsa("384"),
        "ecdsa-sha2-nistp521" => ecdsa("521"),
        "sk-ecdsa-sha2-nistp256@openssh.com" => format!("{} · FIDO2", ecdsa("256")),
        "ssh-rsa" | "rsa-sha2-256" | "rsa-sha2-512" => match record.bits {
            Some(b) => format!("RSA {b}"),
            None => "RSA".into(),
        },
        "ssh-dss" => "DSA".into(),
        "" => "Unknown".into(),
        other => other.to_string(),
    }
}

/// Key type and size shown in the randomart header, the way `ssh-keygen` prints them.
fn randomart_title(key: &PublicKey) -> String {
    let data = key.key_data();
    let kind = match key.algorithm() {
        Algorithm::Ed25519 => "ED25519",
        Algorithm::Ecdsa { .. } => "ECDSA",
        Algorithm::Rsa { .. } => "RSA",
        Algorithm::Dsa => "DSA",
        Algorithm::SkEd25519 => "ED25519-SK",
        Algorithm::SkEcdsaSha2NistP256 => "ECDSA-SK",
        _ => "UNKNOWN",
    };
    match key_bits(data) {
        Some(bits) => format!("[{kind} {bits}]"),
        None => format!("[{kind}]"),
    }
}

const ART_W: usize = 17;
const ART_H: usize = 9;
const ART_SYMBOLS: &[u8; 17] = b" .o+=*BOX@%&#/^SE";

/// Draws `digest` with the "drunken bishop" walk used by OpenSSH.
fn drunken_bishop(digest: &[u8], title: &str, hash_name: &str) -> String {
    let mut field = [[0u8; ART_W]; ART_H];
    let (mut x, mut y) = (ART_W / 2, ART_H / 2);
    // Each counter saturates below the start/end markers.
    let cap = (ART_SYMBOLS.len() - 3) as u8;
    for &byte in digest {
        let mut bits = byte;
        for _ in 0..4 {
            x = if bits & 1 == 1 { (x + 1).min(ART_W - 1) } else { x.saturating_sub(1) };
            y = if bits & 2 == 2 { (y + 1).min(ART_H - 1) } else { y.saturating_sub(1) };
            if field[y][x] < cap {
                field[y][x] += 1;
            }
            bits >>= 2;
        }
    }
    field[ART_H / 2][ART_W / 2] = (ART_SYMBOLS.len() - 2) as u8;
    field[y][x] = (ART_SYMBOLS.len() - 1) as u8;

    let border = |label: &str| {
        let label: String = label.chars().take(ART_W).collect();
        let len = label.chars().count();
        let left = (ART_W - len) / 2;
        format!("+{}{}{}+", "-".repeat(left), label, "-".repeat(ART_W - len - left))
    };
    let mut out = border(title);
    out.push('\n');
    for row in &field {
        out.push('|');
        for &v in row {
            out.push(ART_SYMBOLS[v as usize] as char);
        }
        out.push_str("|\n");
    }
    out.push_str(&border(&format!("[{hash_name}]")));
    out
}

/// OpenSSH-style randomart ("drunken bishop") for a public key line.
pub fn randomart(public_key_line: &str) -> String {
    let Ok(key) = PublicKey::from_openssh(public_key_line.trim()) else {
        return String::new();
    };
    let fp = key.fingerprint(HashAlg::Sha256);
    drunken_bishop(fp.as_bytes(), &randomart_title(&key), "SHA256")
}

/// "weak" (RSA < 3072, DSA), "noPassphrase".
pub fn warnings(record: &KeyRecord) -> Vec<String> {
    let mut out = Vec::new();
    let weak = match record.algorithm.as_str() {
        "ssh-dss" => true,
        "ssh-rsa" | "rsa-sha2-256" | "rsa-sha2-512" => record.bits.is_none_or(|b| b < 3072),
        _ => false,
    };
    if weak {
        out.push("weak".to_string());
    }
    if !record.has_passphrase {
        out.push("noPassphrase".to_string());
    }
    out
}

/// Splits a public key line into (algorithm, blob, comment), validating the parts that
/// end up in shell commands. Options in front (authorized_keys style) are skipped.
fn split_public_line(line: &str) -> Option<(String, String, String)> {
    let line = line.trim();
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let idx = tokens.iter().position(|t| is_key_type(t))?;
    let alg = tokens[idx];
    let blob = *tokens.get(idx + 1)?;
    if blob.len() < 16 || !blob.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=') {
        return None;
    }
    let comment = clean_comment(&tokens[idx + 2..].join(" "));
    Some((alg.to_string(), blob.to_string(), comment))
}

fn is_key_type(t: &str) -> bool {
    t.starts_with("ssh-") || t.starts_with("ecdsa-sha2-") || t.starts_with("sk-ssh-") || t.starts_with("sk-ecdsa-") || t.starts_with("rsa-sha2-")
}

const INVALID_KEY_CMD: &str = "echo 'watermelon: invalid public key' >&2; exit 2";

/// Idempotent POSIX sh snippet that appends the key to ~/.ssh/authorized_keys with
/// correct permissions, only if it is not there yet. Prints "added" or "present".
/// The match is on the key blob, so a copy with another comment or options counts.
pub fn install_command(public_key_line: &str) -> String {
    let Some((alg, blob, comment)) = split_public_line(public_key_line) else {
        return INVALID_KEY_CMD.to_string();
    };
    let line = if comment.is_empty() { format!("{alg} {blob}") } else { format!("{alg} {blob} {comment}") };
    let blob_q = shell_quote(&blob);
    let line_q = shell_quote(&line);
    format!(
        concat!(
            "umask 077; d=\"$HOME/.ssh\"; f=\"$d/authorized_keys\"; ",
            "mkdir -p \"$d\" && chmod 700 \"$d\" && touch \"$f\" && chmod 600 \"$f\" || exit 1; ",
            "if awk -v b={blob} '!/^[ \\t]*#/ {{ for (i = 1; i <= NF; i++) if ($i == b) {{ found = 1; exit }} }} END {{ exit !found }}' \"$f\"; ",
            "then echo present; ",
            "else if [ -s \"$f\" ] && [ -n \"$(tail -c 1 \"$f\")\" ]; then echo >> \"$f\"; fi; ",
            "printf '%s\\n' {line} >> \"$f\" && echo added || exit 1; fi; ",
            "if command -v restorecon >/dev/null 2>&1; then restorecon -R \"$d\" >/dev/null 2>&1; fi; exit 0"
        ),
        blob = blob_q,
        line = line_q,
    )
}

/// POSIX sh snippet that removes every line with this key blob from authorized_keys.
/// Prints "removed" or "absent".
pub fn remove_command(public_key_line: &str) -> String {
    let Some((_, blob, _)) = split_public_line(public_key_line) else {
        return INVALID_KEY_CMD.to_string();
    };
    format!(
        concat!(
            "umask 077; f=\"$HOME/.ssh/authorized_keys\"; ",
            "if [ ! -f \"$f\" ]; then echo absent; exit 0; fi; ",
            "t=\"$f.wm-tmp.$$\"; ",
            "awk -v b={blob} '{{ for (i = 1; i <= NF; i++) if ($i == b) {{ n++; next }}; print }} END {{ exit (n ? 10 : 0) }}' \"$f\" > \"$t\"; s=$?; ",
            "if [ \"$s\" -eq 10 ]; then chmod 600 \"$t\" && mv -f \"$t\" \"$f\" && echo removed || exit 1; ",
            "elif [ \"$s\" -eq 0 ]; then rm -f \"$t\"; echo absent; ",
            "else rm -f \"$t\"; exit 1; fi"
        ),
        blob = shell_quote(&blob),
    )
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FoundKey {
    pub path: String,
    pub algorithm: String,
    pub fingerprint: String,
    pub comment: String,
    pub encrypted: bool,
    pub public_key: Option<String>,
}

/// Default places to look: ~/.ssh, ~/Downloads, ~/Documents, ~/Desktop.
pub fn default_scan_roots() -> Vec<PathBuf> {
    let home = crate::paths::home_dir();
    let user = directories::UserDirs::new();
    let mut roots = vec![home.join(".ssh")];
    let pick = |dir: Option<&Path>, fallback: &str| dir.map(Path::to_path_buf).unwrap_or_else(|| home.join(fallback));
    roots.push(pick(user.as_ref().and_then(|u| u.download_dir()), "Downloads"));
    roots.push(pick(user.as_ref().and_then(|u| u.document_dir()), "Documents"));
    roots.push(pick(user.as_ref().and_then(|u| u.desktop_dir()), "Desktop"));
    let mut seen = HashSet::new();
    roots.retain(|r| r != &home && r.is_dir() && seen.insert(r.clone()));
    roots
}

/// Directories that never hold keys worth importing and can be enormous.
const SKIP_DIRS: &[&str] =
    &[".git", ".hg", ".svn", "node_modules", "__pycache__", ".cache", ".npm", ".cargo", ".rustup", ".venv", "venv", ".Trash"];

/// Finds private keys under `roots` (depth/time limited, never follows symlinks).
/// Depth counts like `find -maxdepth`: 1 looks only at the files directly inside each
/// root, 2 also at those one folder down, and so on. A root is opened as given, but no
/// link below it is ever followed.
pub fn scan_disk(roots: &[PathBuf], max_depth: usize, budget: Duration) -> Vec<FoundKey> {
    let started = Instant::now();
    let mut found = Vec::new();
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();
    for root in roots {
        if max_depth == 0 {
            break;
        }
        // (directory, depth of its entries)
        let mut stack = vec![(root.clone(), 1usize)];
        while let Some((dir, depth)) = stack.pop() {
            if started.elapsed() > budget {
                return found;
            }
            let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if !seen_dirs.insert(canonical) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            let mut subdirs = Vec::new();
            for entry in entries.flatten() {
                if started.elapsed() > budget {
                    return found;
                }
                let Ok(ft) = entry.file_type() else { continue };
                let path = entry.path();
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    let name = entry.file_name();
                    if depth < max_depth && !SKIP_DIRS.iter().any(|s| name.as_os_str() == *s) {
                        subdirs.push(path);
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if meta.len() == 0 || meta.len() > MAX_KEY_FILE {
                    continue;
                }
                if let Some(key) = inspect_key_file(&path) {
                    let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if seen_files.insert(canonical) {
                        found.push(key);
                    }
                }
            }
            subdirs.sort();
            for sub in subdirs.into_iter().rev() {
                stack.push((sub, depth + 1));
            }
        }
    }
    found
}

/// Reads one candidate file (without following a symlink) and describes the key in it.
fn inspect_key_file(path: &Path) -> Option<FoundKey> {
    use std::io::Read;
    let before = std::fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let after = file.metadata().ok()?;
    if !after.is_file() || !same_file(&before, &after) {
        // Swapped for a link (or something else) between the walk and the open.
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_KEY_FILE + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_KEY_FILE || buf.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(&buf).ok()?;
    describe_key_text(text, &path.to_string_lossy())
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len()
}

/// Recognizes a private key by its header and extracts what can be read without a passphrase.
pub fn describe_key_text(text: &str, path: &str) -> Option<FoundKey> {
    let text = normalize_key_text(text);
    let first = text.lines().next()?.to_string();
    let mut found = FoundKey {
        path: path.to_string(),
        algorithm: String::new(),
        fingerprint: String::new(),
        comment: String::new(),
        encrypted: false,
        public_key: None,
    };
    let fill_public = |found: &mut FoundKey, public: &PublicKey| {
        found.algorithm = public.algorithm().as_str().to_string();
        found.fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
        let mut p = public.clone();
        p.set_comment(clean_comment(&found.comment));
        found.public_key = p.to_openssh().ok().map(|s| s.trim_end().to_string());
    };

    if let Some(rest) = first.strip_prefix("PuTTY-User-Key-File-") {
        let alg = rest.split_once(':').map(|(_, a)| a.trim().to_string()).unwrap_or_default();
        found.algorithm = alg;
        found.encrypted = needs_passphrase(&text);
        found.comment = text.lines().find_map(|l| l.strip_prefix("Comment:")).map(|c| clean_comment(c.trim())).unwrap_or_default();
        if let Some(public) = ppk_public_key(&text) {
            fill_public(&mut found, &public);
        }
        return Some(found);
    }

    let pem_kind = match first.as_str() {
        "-----BEGIN OPENSSH PRIVATE KEY-----" => "openssh",
        "-----BEGIN RSA PRIVATE KEY-----" => "rsa",
        "-----BEGIN EC PRIVATE KEY-----" => "ec",
        "-----BEGIN DSA PRIVATE KEY-----" => "dsa",
        "-----BEGIN PRIVATE KEY-----" => "pkcs8",
        "-----BEGIN ENCRYPTED PRIVATE KEY-----" => "pkcs8-encrypted",
        _ => return None,
    };
    found.encrypted = needs_passphrase(&text);
    if pem_kind == "openssh" {
        // The public half of an OpenSSH key is stored in clear even when encrypted.
        if let Ok(key) = PrivateKey::from_openssh(text.as_bytes()) {
            found.comment = clean_comment(key.comment().as_str_lossy());
            fill_public(&mut found, key.public_key());
        }
        return Some(found);
    }
    if !found.encrypted
        && let Ok(key) = russh::keys::decode_secret_key(&text, None)
    {
        found.comment = clean_comment(key.comment().as_str_lossy());
        fill_public(&mut found, key.public_key());
        return Some(found);
    }
    found.algorithm = match pem_kind {
        "rsa" => "ssh-rsa".into(),
        "dsa" => "ssh-dss".into(),
        "ec" => "ecdsa".into(),
        _ => String::new(),
    };
    Some(found)
}

/// The public key of a PuTTY key file (stored unencrypted in "Public-Lines").
fn ppk_public_key(text: &str) -> Option<PublicKey> {
    let mut lines = text.lines();
    let count: usize = lines.by_ref().find_map(|l| l.strip_prefix("Public-Lines:")).and_then(|n| n.trim().parse().ok())?;
    if count > 64 {
        return None;
    }
    let b64: String = lines.take(count).map(str::trim).collect();
    let blob = crate::crypto::unb64(&b64).ok()?;
    PublicKey::from_bytes(&blob).ok()
}

/// "SHA256:<base64 without padding>" of a raw public key blob.
pub fn fingerprint_of_blob(blob: &[u8]) -> String {
    let digest = sha2::Sha256::digest(blob);
    format!("SHA256:{}", crate::crypto::b64(&digest).trim_end_matches('='))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed25519() -> PrivateKey {
        generate("ed25519", "alice@laptop").unwrap()
    }

    #[test]
    fn generate_all_fast_algorithms() {
        for (alg, name, bits) in [
            ("ed25519", "ssh-ed25519", 256),
            ("ecdsa-p256", "ecdsa-sha2-nistp256", 256),
            ("ecdsa-p384", "ecdsa-sha2-nistp384", 384),
            ("ecdsa-p521", "ecdsa-sha2-nistp521", 521),
        ] {
            let key = generate(alg, "c").unwrap();
            let rec = record_for(&key, "k", false, None);
            assert_eq!(rec.algorithm, name);
            assert_eq!(rec.bits, Some(bits));
            assert!(rec.fingerprint.starts_with("SHA256:"), "{}", rec.fingerprint);
            assert_eq!(rec.fingerprint.len(), "SHA256:".len() + 43);
            assert!(rec.public_key.starts_with(name));
            assert!(rec.public_key.ends_with(" c"));
        }
        assert!(generate("dsa", "").is_err());
    }

    #[test]
    fn generate_rsa() {
        let key = generate("rsa-3072", "r").unwrap();
        let rec = record_for(&key, "r", false, None);
        assert_eq!(rec.algorithm, "ssh-rsa");
        assert_eq!(rec.bits, Some(3072));
        assert_eq!(label(&rec), "RSA 3072");
        assert!(!warnings(&rec).contains(&"weak".to_string()));
    }

    #[test]
    fn roundtrip_without_passphrase() {
        let key = ed25519();
        let pem = encode_openssh(&key, None).unwrap();
        assert!(pem.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
        assert!(!needs_passphrase(&pem));
        let back = decode(&pem, None).unwrap();
        assert_eq!(public_line(&back), public_line(&key));
        // An empty passphrase means "no passphrase".
        let pem2 = encode_openssh(&key, Some("")).unwrap();
        assert!(!needs_passphrase(&pem2));
        // A passphrase given for an unencrypted key is ignored.
        assert!(decode(&pem2, Some("whatever")).is_ok());
    }

    #[test]
    fn roundtrip_with_passphrase() {
        let key = generate("ecdsa-p256", "bob").unwrap();
        let pem = encode_openssh(&key, Some("correct horse")).unwrap();
        assert!(needs_passphrase(&pem));
        let err = decode(&pem, None).unwrap_err();
        assert_eq!(err.kind(), "key");
        assert!(decode(&pem, Some("wrong")).is_err());
        let back = decode(&pem, Some("correct horse")).unwrap();
        assert_eq!(public_line(&back), public_line(&key));
        assert_eq!(back.comment().as_str_lossy(), "bob");
    }

    #[test]
    fn decode_tolerates_indentation_and_crlf() {
        let key = ed25519();
        let pem = encode_openssh(&key, None).unwrap();
        let messy: String = format!("\u{feff}\r\n{}", pem.lines().map(|l| format!("   {l}\r\n")).collect::<String>());
        let back = decode(&messy, None).unwrap();
        assert_eq!(public_line(&back), public_line(&key));
    }

    #[test]
    fn decode_pkcs8_pem() {
        let key = ed25519();
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem(&key, &mut pem).unwrap();
        let pem = String::from_utf8(pem).unwrap();
        assert!(!needs_passphrase(&pem));
        let back = decode(&pem, None).unwrap();
        assert_eq!(back.public_key().key_data(), key.public_key().key_data());
        let found = describe_key_text(&pem, "/x").unwrap();
        assert!(!found.encrypted);
        assert_eq!(found.algorithm, "ssh-ed25519");
        assert_eq!(found.fingerprint, key.fingerprint(HashAlg::Sha256).to_string());
    }

    #[test]
    fn ppk_detection_reads_public_lines() {
        let key = ed25519();
        let blob = key.public_key().to_bytes().unwrap();
        let b64 = crate::crypto::b64(&blob);
        let ppk = format!(
            "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: aes256-cbc\nComment: putty key\nPublic-Lines: 1\n{b64}\nKey-Derivation: Argon2id\nPrivate-Lines: 1\nAAAA\nPrivate-MAC: 00\n"
        );
        assert!(needs_passphrase(&ppk));
        let found = describe_key_text(&ppk, "/k.ppk").unwrap();
        assert!(found.encrypted);
        assert_eq!(found.algorithm, "ssh-ed25519");
        assert_eq!(found.comment, "putty key");
        assert_eq!(found.fingerprint, key.fingerprint(HashAlg::Sha256).to_string());
        assert!(found.public_key.unwrap().ends_with(" putty key"));
        assert!(!needs_passphrase(&ppk.replace("aes256-cbc", "none")));
    }

    #[test]
    fn labels_and_warnings() {
        let mut rec = KeyRecord { algorithm: "ssh-ed25519".into(), bits: Some(256), has_passphrase: true, ..Default::default() };
        assert_eq!(label(&rec), "Ed25519");
        assert!(warnings(&rec).is_empty());
        rec.has_passphrase = false;
        assert_eq!(warnings(&rec), vec!["noPassphrase"]);
        rec.algorithm = "ssh-rsa".into();
        rec.bits = Some(2048);
        assert_eq!(label(&rec), "RSA 2048");
        assert_eq!(warnings(&rec), vec!["weak", "noPassphrase"]);
        rec.bits = Some(4096);
        assert_eq!(warnings(&rec), vec!["noPassphrase"]);
        rec.algorithm = "ssh-dss".into();
        assert_eq!(label(&rec), "DSA");
        assert!(warnings(&rec).contains(&"weak".to_string()));
        rec.algorithm = "ecdsa-sha2-nistp384".into();
        assert_eq!(label(&rec), "ECDSA P-384");
        rec.algorithm = "sk-ssh-ed25519@openssh.com".into();
        assert_eq!(label(&rec), "Ed25519 · FIDO2");
        rec.algorithm = "sk-ecdsa-sha2-nistp256@openssh.com".into();
        assert_eq!(label(&rec), "ECDSA P-256 · FIDO2");
    }

    #[test]
    fn randomart_shape_and_reference() {
        let key = ed25519();
        let line = public_line(&key);
        let art = randomart(&line);
        let rows: Vec<&str> = art.lines().collect();
        assert_eq!(rows.len(), 11);
        assert_eq!(rows[0], "+--[ED25519 256]--+");
        assert_eq!(rows[10], "+----[SHA256]-----+");
        for r in &rows[1..10] {
            assert_eq!(r.chars().count(), 19);
            assert!(r.starts_with('|') && r.ends_with('|'));
        }
        assert!(art.contains('E'));
        // Same walk as the reference implementation in the key library.
        let reference = key.fingerprint(HashAlg::Sha256).to_randomart("[ED25519 256]");
        let ref_rows: Vec<&str> = reference.lines().collect();
        assert_eq!(&rows[1..10], &ref_rows[1..10]);
        assert_eq!(randomart("not a key"), "");
    }

    #[test]
    fn randomart_known_vector() {
        // A fixed digest: the walk is deterministic.
        let digest = [0u8; 32];
        let art = drunken_bishop(&digest, "[RSA 3072]", "SHA256");
        let rows: Vec<&str> = art.lines().collect();
        assert_eq!(rows[0], "+---[RSA 3072]----+");
        // Every move goes up-left: four diagonal steps, three along the top edge, then
        // the bishop stays in the corner, where it ends.
        assert_eq!(rows[1], "|E....            |");
        assert_eq!(rows[2], "|     .           |");
        assert_eq!(rows[4], "|       .         |");
        assert_eq!(rows[5], "|        S        |");
        assert_eq!(rows[9], "|                 |");
    }

    #[test]
    fn install_and_remove_commands_work_in_sh() {
        let key = ed25519();
        let mut line = public_line(&key);
        line.push_str(" it's $(touch pwned) `id`");
        let install = install_command(&line);
        let remove = remove_command(&line);
        assert!(install.contains(r"'ssh-ed25519 "), "the key line is single-quoted: {install}");

        let home = tempfile::tempdir().unwrap();
        let run = |cmd: &str| {
            let out = std::process::Command::new("sh").arg("-c").arg(cmd).env("HOME", home.path()).current_dir(home.path()).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        // Existing file without a trailing newline, and an unrelated key.
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        let ak = home.path().join(".ssh/authorized_keys");
        std::fs::write(&ak, "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOtherKeyOtherKeyOtherKeyOtherKey other").unwrap();
        assert_eq!(run(&install), "added");
        assert_eq!(run(&install), "present");
        assert!(!home.path().join("pwned").exists());
        let content = std::fs::read_to_string(&ak).unwrap();
        assert_eq!(content.lines().count(), 2);
        assert!(content.ends_with('\n'));
        assert!(content.contains("it's $(touch pwned) `id`"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&ak).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(home.path().join(".ssh")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // Same blob with a different comment and options counts as present.
        let blob = line.split_whitespace().nth(1).unwrap();
        std::fs::write(&ak, format!("from=\"10.0.0.1\" ssh-ed25519 {blob} renamed\n# ssh-ed25519 {blob}\n")).unwrap();
        assert_eq!(run(&install), "present");
        assert_eq!(run(&remove), "removed");
        assert_eq!(std::fs::read_to_string(&ak).unwrap(), "");
        assert_eq!(run(&remove), "absent");
        std::fs::remove_file(&ak).unwrap();
        assert_eq!(run(&remove), "absent");
        // A fresh home with no ~/.ssh at all.
        std::fs::remove_dir_all(home.path().join(".ssh")).unwrap();
        assert_eq!(run(&install), "added");
        assert_eq!(std::fs::read_to_string(&ak).unwrap().lines().count(), 1);
    }

    #[test]
    fn commands_reject_garbage() {
        assert_eq!(install_command("'; rm -rf / #"), INVALID_KEY_CMD);
        assert_eq!(remove_command("ssh-ed25519 AAAA'$(x)'AAAAAAAAAAAAAAAAAAAA"), INVALID_KEY_CMD);
        assert_eq!(remove_command(""), INVALID_KEY_CMD);
    }

    #[test]
    fn scan_finds_keys_and_skips_links_and_binaries() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        let plain = ed25519();
        let enc = generate("ecdsa-p256", "secret").unwrap();
        std::fs::write(p.join("id_ed25519"), encode_openssh(&plain, None).unwrap().as_bytes()).unwrap();
        std::fs::write(p.join("id_ed25519.pub"), public_line(&plain)).unwrap();
        std::fs::create_dir_all(p.join("a/b/c")).unwrap();
        std::fs::write(p.join("a/enc_key"), encode_openssh(&enc, Some("pw")).unwrap().as_bytes()).unwrap();
        std::fs::write(p.join("a/b/c/deep_key"), encode_openssh(&plain, None).unwrap().as_bytes()).unwrap();
        std::fs::write(p.join("rsa_enc.pem"), "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\nAAAA\n-----END RSA PRIVATE KEY-----\n").unwrap();
        let mut binary = b"-----BEGIN OPENSSH PRIVATE KEY-----\n".to_vec();
        binary.push(0);
        std::fs::write(p.join("binary"), binary).unwrap();
        let mut huge = b"-----BEGIN OPENSSH PRIVATE KEY-----\n".to_vec();
        huge.resize(70 * 1024, b'A');
        std::fs::write(p.join("huge"), huge).unwrap();
        std::fs::create_dir_all(p.join("node_modules")).unwrap();
        std::fs::write(p.join("node_modules/key"), encode_openssh(&plain, None).unwrap().as_bytes()).unwrap();
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("linked_key"), encode_openssh(&plain, None).unwrap().as_bytes()).unwrap();
            std::os::unix::fs::symlink(outside.path(), p.join("link_dir")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("linked_key"), p.join("link_file")).unwrap();
            let found = scan_disk(&[p.to_path_buf()], 5, Duration::from_secs(10));
            assert!(found.iter().all(|f| !f.path.contains("link")), "{found:?}");
        }

        assert!(scan_disk(&[p.to_path_buf()], 0, Duration::from_secs(10)).is_empty());
        let only_root = scan_disk(&[p.to_path_buf()], 1, Duration::from_secs(10));
        assert!(only_root.iter().all(|f| Path::new(&f.path).parent() == Some(p)), "{only_root:?}");
        assert_eq!(only_root.len(), 2);
        let found = scan_disk(&[p.to_path_buf()], 2, Duration::from_secs(10));
        let names: Vec<String> = found.iter().map(|f| Path::new(&f.path).file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert!(names.contains(&"id_ed25519".to_string()), "{names:?}");
        assert!(names.contains(&"enc_key".to_string()));
        assert!(names.contains(&"rsa_enc.pem".to_string()));
        assert!(!names.contains(&"deep_key".to_string()), "depth limit");
        for skipped in ["id_ed25519.pub", "binary", "huge"] {
            assert!(!names.contains(&skipped.to_string()), "{skipped}");
        }
        let enc_found = found.iter().find(|f| f.path.ends_with("enc_key")).unwrap();
        assert!(enc_found.encrypted);
        assert_eq!(enc_found.algorithm, "ecdsa-sha2-nistp256");
        // The comment of an encrypted OpenSSH key is inside the encrypted part.
        assert_eq!(enc_found.comment, "");
        assert_eq!(enc_found.fingerprint, enc.fingerprint(HashAlg::Sha256).to_string());
        let rsa = found.iter().find(|f| f.path.ends_with("rsa_enc.pem")).unwrap();
        assert!(rsa.encrypted && rsa.public_key.is_none() && rsa.algorithm == "ssh-rsa");
        let plain_found = found.iter().find(|f| f.path.ends_with("id_ed25519")).unwrap();
        assert!(!plain_found.encrypted);
        assert_eq!(plain_found.public_key.as_deref(), Some(public_line(&plain).as_str()));

        let deep = scan_disk(&[p.to_path_buf()], 4, Duration::from_secs(10));
        assert!(deep.iter().any(|f| f.path.ends_with("deep_key")));
        assert!(!deep.iter().any(|f| f.path.contains("node_modules")));
        // Overlapping roots do not report a file twice.
        let twice = scan_disk(&[p.to_path_buf(), p.join("a")], 4, Duration::from_secs(10));
        assert_eq!(twice.len(), deep.len());
        // A zero budget returns quickly.
        assert!(scan_disk(&[p.to_path_buf()], 3, Duration::ZERO).len() <= deep.len());
    }

    /// Interop with the system OpenSSH when it is installed (skipped otherwise).
    #[test]
    fn interop_with_ssh_keygen() {
        let Ok(out) = std::process::Command::new("ssh-keygen").arg("-?").output() else { return };
        let _ = out;
        let dir = tempfile::tempdir().unwrap();
        // ssh-keygen reads our encrypted key and agrees on the fingerprint and art.
        let key = generate("ed25519", "interop").unwrap();
        let path = dir.path().join("ours");
        std::fs::write(&path, encode_openssh(&key, Some("pw")).unwrap().as_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let out = std::process::Command::new("ssh-keygen").args(["-y", "-P", "pw", "-f"]).arg(&path).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let theirs = String::from_utf8(out.stdout).unwrap();
        let ours = public_line(&key);
        assert_eq!(theirs.split_whitespace().nth(1), ours.split_whitespace().nth(1));
        let pubfile = dir.path().join("ours.pub");
        std::fs::write(&pubfile, format!("{ours}\n")).unwrap();
        let out = std::process::Command::new("ssh-keygen").args(["-lv", "-f"]).arg(&pubfile).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let mut lines = text.lines();
        let first = lines.next().unwrap();
        assert!(first.contains(&record_for(&key, "", true, None).fingerprint), "{first}");
        let art: Vec<&str> = lines.collect();
        assert_eq!(art.join("\n"), randomart(&ours));

        // We read a key that ssh-keygen generated, with and without a passphrase.
        for (alg, pass) in [("ed25519", ""), ("ecdsa", "secret pass")] {
            let p = dir.path().join(format!("theirs_{alg}"));
            let st = std::process::Command::new("ssh-keygen")
                .args(["-q", "-t", alg, "-N", pass, "-C", "made-by-openssh", "-f"])
                .arg(&p)
                .status()
                .unwrap();
            assert!(st.success());
            let text = std::fs::read_to_string(&p).unwrap();
            assert_eq!(needs_passphrase(&text), !pass.is_empty());
            let decoded = decode(&text, Some(pass)).unwrap();
            let pubtext = std::fs::read_to_string(p.with_extension("pub")).unwrap();
            assert_eq!(public_line(&decoded), pubtext.trim());
            let found = describe_key_text(&text, "x").unwrap();
            assert_eq!(found.encrypted, !pass.is_empty());
            assert_eq!(found.fingerprint, decoded.fingerprint(HashAlg::Sha256).to_string());
        }
    }

    #[test]
    fn blob_fingerprint_matches_library() {
        let key = ed25519();
        let blob = key.public_key().to_bytes().unwrap();
        assert_eq!(fingerprint_of_blob(&blob), key.fingerprint(HashAlg::Sha256).to_string());
    }
}
