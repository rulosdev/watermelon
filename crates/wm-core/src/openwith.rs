//! Which server files may be handed to the desktop's default app ("Open with local app").
//!
//! The desktop picks the app from the file's MIME type, found from its name, its content
//! or both, and some handlers run whatever they get: Wine and Windows-game launchers take
//! `.exe`/`.msi`, `java -jar` takes `.jar`, desktop entries launch commands. A server (or
//! another user on it) chooses both the name and the bytes, so the local copy is
//! classified every way the desktop might see it:
//!
//! - `xdg-mime query filetype`, which is what `xdg-open` uses (KDE answers by name and
//!   content, GNOME through gio),
//! - gio's type by name alone and its combined type,
//! - KDE's type by content alone (`kmimetypefinder -c`),
//! - our own sniffing of executable formats, which works without any of those tools.
//!
//! Each type is walked up its parents in the shared MIME database (`text/x-python` is a
//! kind of `application/x-executable`, `application/x-bat` a kind of `text/plain`). A
//! file opens only when no view of it is executable-capable, the desktop's type is a
//! document, image, audio or video type, and the other views agree with it. Everything
//! else is refused, and the UI offers to download the file instead.
//!
//! Windows picks the app from the extension alone, so there the desktop's type comes from
//! a fixed list of extensions (`WINDOWS_TYPES`), and the content is still sniffed.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(not(windows))]
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::time::Duration;

use serde::Serialize;

/// What the check decided for one file.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    /// The file's type as the desktop sees it ("application/octet-stream" when unknown).
    pub mime: String,
    /// Why it must not be opened. None: it may be handed to the default app.
    pub refused: Option<String>,
}

/// Types whose usual handlers run code, and everything below them in the MIME tree.
const DENY: &[&str] = &[
    // native programs and libraries
    "application/x-executable",
    "application/x-pie-executable",
    "application/x-sharedlib",
    "application/x-mach-binary",
    "application/vnd.appimage",
    "application/x-iso9660-appimage",
    // Windows programs and installers (Wine, game launchers)
    "application/x-msdownload",
    "application/x-ms-dos-executable",
    "application/x-dosexec",
    "application/vnd.microsoft.portable-executable",
    "application/x-ms-ne-executable",
    "application/x-msi",
    "application/x-ms-shortcut",
    "application/x-bat",
    "text/x-ms-regedit",
    "application/hta",
    "text/vbscript",
    "text/jscript",
    "application/x-powershell",
    "application/x-mswinurl",
    "application/x-ms-application",
    // desktop launchers and package installers
    "application/x-desktop",
    "application/x-nautilus-link",
    "application/vnd.flatpak",
    "application/vnd.flatpak.ref",
    "application/vnd.flatpak.repo",
    "application/vnd.debian.binary-package",
    "application/x-rpm",
    "application/x-source-rpm",
    "application/vnd.snap",
    "application/x-ica",
    // scripts (most are below application/x-executable already)
    "text/x-shellscript",
    "application/x-shellscript",
    "application/x-perl",
    "text/x-python",
    "text/x-python3",
    "application/x-python-bytecode",
    "application/x-ruby",
    "text/x-tcl",
    // Java
    "application/java-archive",
    "application/x-java-archive",
    "application/x-java",
    "application/x-java-jnlp-file",
    "application/vnd.android.package-archive",
];

/// Wine registers one of these for every Windows file extension it knows.
const DENY_PREFIX: &[&str] = &["application/x-wine-extension"];

/// What "don't know" looks like in each tool's answer.
const UNKNOWN: &[&str] = &["application/octet-stream", "application/x-zerosize", "inode/x-empty", "text/x-empty"];

/// Types the default app may open: documents, images, audio and video. The type itself
/// must match, not a parent: many app formats are text underneath (launchers, project
/// files that run scripts when opened), so `text/plain` as an ancestor proves nothing.
fn is_allowed(t: &str) -> bool {
    ["text/", "image/", "audio/", "video/", "application/vnd.oasis.opendocument.", "application/vnd.openxmlformats-officedocument."]
        .iter()
        .any(|p| t.starts_with(p))
        || t == "application/pdf"
}

/// Executable-capable, or not a plain file at all (`inode/*`, other than "empty").
fn is_denied(t: &str) -> bool {
    DENY.contains(&t) || DENY_PREFIX.iter().any(|p| t.starts_with(p)) || (t.starts_with("inode/") && !UNKNOWN.contains(&t))
}

fn is_unknown(t: &str) -> bool {
    UNKNOWN.contains(&t)
}

// ------------------------------------------------------------------ the MIME database

/// Parent types and aliases from shared-mime-info (`mime/subclasses`, `mime/aliases`).
#[derive(Default, Debug)]
pub struct MimeDb {
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
}

impl MimeDb {
    /// Reads the database the desktop uses: `$XDG_DATA_HOME` (Wine and others add types
    /// there) and `$XDG_DATA_DIRS`. Missing files just mean fewer parents.
    pub fn load() -> MimeDb {
        let mut db = MimeDb::default();
        for dir in data_dirs() {
            let read = |f: &str| read_bounded(&dir.join("mime").join(f), 8 << 20).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            db.add(&read("subclasses"), &read("aliases"));
        }
        db
    }

    /// Adds `child parent` and `alias canonical` lines.
    pub fn add(&mut self, subclasses: &str, aliases: &str) {
        for (a, b) in pairs(aliases) {
            self.aliases.entry(a).or_insert(b);
        }
        for (child, parent) in pairs(subclasses) {
            let v = self.parents.entry(child).or_default();
            if !v.contains(&parent) {
                v.push(parent);
            }
        }
    }

    /// The canonical, lower-case name of a type.
    pub fn canonical(&self, t: &str) -> String {
        let t = t.trim().to_ascii_lowercase();
        self.aliases.get(&t).cloned().unwrap_or(t)
    }

    /// The type and all its ancestors (aliases resolved, `text/*` under `text/plain`).
    pub fn lineage(&self, t: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([self.canonical(t)]);
        // A broken or hostile database can't make this loop forever.
        while let Some(t) = queue.pop_front() {
            if !seen.insert(t.clone()) || out.len() >= 64 {
                continue;
            }
            for p in self.parents.get(&t).into_iter().flatten() {
                queue.push_back(self.canonical(p));
            }
            if t.starts_with("text/") && t != "text/plain" {
                queue.push_back("text/plain".into());
            }
            out.push(t);
        }
        out
    }
}

fn pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines().filter_map(|l| {
        let mut it = l.split_whitespace();
        match (it.next(), it.next()) {
            (Some(a), Some(b)) if !a.starts_with('#') => Some((a.to_ascii_lowercase(), b.to_ascii_lowercase())),
            _ => None,
        }
    })
}

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| crate::paths::home_dir().join(".local/share"));
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(home).chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from)).collect()
}

/// Reads at most `max` bytes (a size from metadata can't be trusted: think /proc files).
fn read_bounded(p: &Path, max: u64) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    std::fs::File::open(p).ok()?.take(max).read_to_end(&mut buf).ok()?;
    Some(buf)
}

// ------------------------------------------------------------------ sniffing

/// Recognizes executable-capable formats by their bytes, whatever the name says. Returns
/// a type from [`DENY`], or None (which says nothing about the file being safe).
pub fn sniff(data: &[u8]) -> Option<&'static str> {
    let starts = |m: &[u8]| data.starts_with(m);
    if starts(b"\x7fELF") {
        return Some("application/x-executable");
    }
    if starts(b"MZ") {
        return Some("application/x-dosexec");
    }
    // Mach-O (32/64-bit, both byte orders) and universal binaries, which share their
    // magic with Java class files: both run.
    if [b"\xfe\xed\xfa\xce", b"\xfe\xed\xfa\xcf", b"\xce\xfa\xed\xfe", b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe"].iter().any(|m| starts(*m)) {
        return Some("application/x-mach-binary");
    }
    if starts(b"#!") {
        return Some("text/x-shellscript");
    }
    if starts(b"\x4c\x00\x00\x00\x01\x14\x02\x00") {
        return Some("application/x-ms-shortcut");
    }
    if starts(b"!<arch>\ndebian-binary") {
        return Some("application/vnd.debian.binary-package");
    }
    if starts(b"\xed\xab\xee\xdb") {
        return Some("application/x-rpm");
    }
    if starts(b"PK\x03\x04") {
        if contains(data, b"META-INF/MANIFEST.MF") {
            return Some("application/java-archive");
        }
        if contains(data, b"AndroidManifest.xml") {
            return Some("application/vnd.android.package-archive");
        }
    }
    let head = text_head(data);
    // the first group of a desktop entry (or flatpak ref) after comments and blank lines
    let first = head.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    match first {
        "[Desktop Entry]" | "[KDE Desktop Entry]" => return Some("application/x-desktop"),
        "[Flatpak Ref]" | "[Flatpak Repo]" => return Some("application/vnd.flatpak.ref"),
        _ => {}
    }
    if first.starts_with("REGEDIT4") || first.starts_with("Windows Registry Editor") {
        return Some("text/x-ms-regedit");
    }
    let lower = head.to_ascii_lowercase();
    if lower.contains("<hta:application") {
        return Some("application/hta");
    }
    if lower.contains("<jnlp") {
        return Some("application/x-java-jnlp-file");
    }
    None
}

/// The first 4 KiB as text: UTF-8 (a BOM dropped) or UTF-16LE (how regedit saves).
fn text_head(data: &[u8]) -> String {
    let head = &data[..data.len().min(4096)];
    if let Some(rest) = head.strip_prefix(b"\xff\xfe") {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        return String::from_utf16_lossy(&units);
    }
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    String::from_utf8_lossy(head).into_owned()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    let mut i = 0;
    while let Some(off) = hay.get(i..).and_then(|h| h.iter().position(|&b| b == first)) {
        let at = i + off;
        if hay.get(at + 1..at + needle.len()).is_some_and(|w| w == rest) {
            return true;
        }
        i = at + 1;
    }
    false
}

// ------------------------------------------------------------------ the decision

/// The policy, on the types already collected. `desktop` is the type the opener will
/// use; `others` are the other views (by name, by content, sniffed).
pub fn decide(db: &MimeDb, desktop: Option<&str>, others: &[&str]) -> Verdict {
    let shown = desktop.map(|t| db.canonical(t)).unwrap_or_else(|| "application/octet-stream".into());
    let refuse = |why: String| Verdict { mime: shown.clone(), refused: Some(why) };
    for t in desktop.iter().chain(others) {
        if let Some(bad) = db.lineage(t).iter().find(|a| is_denied(a)) {
            let t = db.canonical(t);
            let kind = if &t == bad { t } else { format!("{t} (a kind of {bad})") };
            return refuse(format!("{kind} files can run code, so they never open in another app."));
        }
    }
    let Some(desktop) = desktop.map(|t| db.canonical(t)).filter(|t| !is_unknown(t)) else {
        return refuse("The desktop can't tell what kind of file this is, so it isn't opened.".into());
    };
    if !is_allowed(&desktop) {
        return refuse(format!("Only documents, images, audio and video open in another app, and this is {desktop}."));
    }
    let family = db.lineage(&desktop);
    for o in others {
        let o = db.canonical(o);
        // "Don't know", another allowed type, or a container the desktop's type is a
        // kind of (an .odt is a zip, an .svg is XML) all agree.
        if !(is_unknown(&o) || is_allowed(&o) || family.contains(&o)) {
            return refuse(format!("Its name says {desktop}, but its content looks like {o}."));
        }
    }
    Verdict { mime: desktop, refused: None }
}

/// Classifies a local file (`sniffed` is [`sniff`] on its bytes). Never runs or opens
/// the file: the tools only read it.
#[cfg(not(windows))]
pub async fn classify(path: &Path, sniffed: Option<&str>) -> Verdict {
    // An absolute path never starts with '-', so no tool reads it as an option.
    let Ok(abs) = std::path::absolute(path) else {
        return Verdict { mime: "application/octet-stream".into(), refused: Some("The file's path is invalid.".into()) };
    };
    let file = abs.as_os_str();
    let xdg_args = [OsStr::new("query"), OsStr::new("filetype"), file];
    let (xdg, gio, kde) = tokio::join!(
        first_line("xdg-mime", &xdg_args),
        gio_types(file),
        async {
            match first_line("kmimetypefinder", &[OsStr::new("-c"), file]).await {
                Some(t) => Some(t),
                None => first_line("kmimetypefinder5", &[OsStr::new("-c"), file]).await,
            }
        },
    );
    let db = tokio::task::spawn_blocking(MimeDb::load).await.unwrap_or_default();
    let (gio_by_name, gio_combined) = gio;
    // xdg-open asks xdg-mime; without it the opener falls back to gio.
    let desktop = xdg.or_else(|| gio_combined.clone());
    let others: Vec<&str> = [gio_by_name.as_deref(), gio_combined.as_deref(), kde.as_deref(), sniffed].into_iter().flatten().collect();
    decide(&db, desktop.as_deref(), &others)
}

/// Classifies a local file (`sniffed` is [`sniff`] on its bytes) by its extension, the
/// way Windows picks the app. Never runs or opens the file.
#[cfg(windows)]
pub async fn classify(path: &Path, sniffed: Option<&str>) -> Verdict {
    decide(&MimeDb::default(), windows_type(path), &sniffed.into_iter().collect::<Vec<_>>())
}

/// The types Windows' default apps get, by extension: documents, images, audio, video and
/// text that open in a viewer or an editor. Some extensions that are text elsewhere run
/// as programs on Windows (.js, .vbs, .wsf, .ps1, .bat, .cmd, .py with Python
/// installed): none of those is here, and neither are macro-enabled Office files.
#[cfg(any(windows, test))]
const WINDOWS_TYPES: &[(&str, &str)] = &[
    ("txt", "text/plain"),
    ("log", "text/plain"),
    ("ini", "text/plain"),
    ("conf", "text/plain"),
    ("cfg", "text/plain"),
    ("md", "text/markdown"),
    ("markdown", "text/markdown"),
    ("csv", "text/csv"),
    ("tsv", "text/tab-separated-values"),
    ("diff", "text/x-patch"),
    ("patch", "text/x-patch"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("css", "text/css"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("jfif", "image/jpeg"),
    ("gif", "image/gif"),
    ("bmp", "image/bmp"),
    ("webp", "image/webp"),
    ("ico", "image/vnd.microsoft.icon"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("avif", "image/avif"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("flac", "audio/flac"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/opus"),
    ("m4a", "audio/mp4"),
    ("aac", "audio/aac"),
    ("wma", "audio/x-ms-wma"),
    ("mid", "audio/midi"),
    ("midi", "audio/midi"),
    ("mp4", "video/mp4"),
    ("m4v", "video/x-m4v"),
    ("mkv", "video/x-matroska"),
    ("webm", "video/webm"),
    ("mov", "video/quicktime"),
    ("avi", "video/x-msvideo"),
    ("wmv", "video/x-ms-wmv"),
    ("mpg", "video/mpeg"),
    ("mpeg", "video/mpeg"),
    ("3gp", "video/3gpp"),
    ("pdf", "application/pdf"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
    ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
];

/// Extensions Windows runs, installs or follows instead of opening, named by a type of
/// [`DENY`] so the refusal says why. Any other extension missing from [`WINDOWS_TYPES`]
/// is refused too.
#[cfg(any(windows, test))]
const WINDOWS_RUNS: &[(&str, &str)] = &[
    ("exe", "application/x-msdownload"),
    ("com", "application/x-msdownload"),
    ("scr", "application/x-msdownload"),
    ("pif", "application/x-msdownload"),
    ("cpl", "application/x-msdownload"),
    ("msi", "application/x-msi"),
    ("msp", "application/x-msi"),
    ("msix", "application/x-ms-application"),
    ("appx", "application/x-ms-application"),
    ("appinstaller", "application/x-ms-application"),
    ("application", "application/x-ms-application"),
    ("appref-ms", "application/x-ms-application"),
    ("bat", "application/x-bat"),
    ("cmd", "application/x-bat"),
    ("ps1", "application/x-powershell"),
    ("psm1", "application/x-powershell"),
    ("vbs", "text/vbscript"),
    ("vbe", "text/vbscript"),
    ("js", "text/jscript"),
    ("jse", "text/jscript"),
    ("wsf", "text/jscript"),
    ("wsh", "text/jscript"),
    ("hta", "application/hta"),
    ("lnk", "application/x-ms-shortcut"),
    ("url", "application/x-mswinurl"),
    ("reg", "text/x-ms-regedit"),
    ("jar", "application/java-archive"),
    ("py", "text/x-python"),
    ("pyw", "text/x-python"),
];

/// The type Windows goes by for `path`: its extension's, case ignored.
#[cfg(any(windows, test))]
fn windows_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    WINDOWS_RUNS.iter().chain(WINDOWS_TYPES).find(|(e, _)| *e == ext).map(|(_, t)| *t)
}

/// gio's type by name alone and its combined type.
#[cfg(not(windows))]
async fn gio_types(file: &OsStr) -> (Option<String>, Option<String>) {
    let Some(out) = run("gio", &[OsStr::new("info"), OsStr::new("-a"), OsStr::new("standard::fast-content-type,standard::content-type"), file]).await else {
        return (None, None);
    };
    let attr = |key: &str| out.lines().find_map(|l| l.trim().strip_prefix(key)).and_then(mime_like);
    (attr("standard::fast-content-type:"), attr("standard::content-type:"))
}

#[cfg(not(windows))]
async fn first_line(program: &str, args: &[&OsStr]) -> Option<String> {
    run(program, args).await.and_then(|o| o.lines().next().and_then(mime_like))
}

/// Runs a query tool with a deadline and a small output cap. None when it is missing,
/// fails or hangs.
#[cfg(not(windows))]
async fn run(program: &str, args: &[&OsStr]) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let work = async {
        let mut out = Vec::new();
        (&mut stdout).take(64 * 1024).read_to_end(&mut out).await.ok()?;
        child.wait().await.ok()?.success().then(|| String::from_utf8_lossy(&out).into_owned())
    };
    tokio::time::timeout(Duration::from_secs(5), work).await.ok().flatten()
}

/// `type/subtype` in lower case, or None for anything else (errors, empty output).
#[cfg(any(not(windows), test))]
fn mime_like(s: &str) -> Option<String> {
    let s = s.trim();
    let ok = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || "!#$&^_.+-".contains(c));
    match s.split_once('/') {
        Some((a, b)) if s.len() <= 255 && ok(a) && ok(b) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slice of the real shared-mime-info database.
    fn db() -> MimeDb {
        let mut db = MimeDb::default();
        db.add(
            "text/x-python application/x-executable\ntext/x-python text/plain\napplication/x-bat text/plain\napplication/x-desktop text/plain\n\
             application/x-dosexec application/x-msdownload\napplication/x-msdownload application/x-executable\n\
             application/vnd.openxmlformats-officedocument.wordprocessingml.document application/zip\napplication/java-archive application/zip\n\
             image/svg+xml application/xml\napplication/xml text/plain\napplication/json application/javascript\n\
             text/javascript application/x-executable\ntext/javascript text/plain\napplication/x-msi application/x-ole-storage\n",
            "application/x-ms-dos-executable application/x-msdownload\napplication/x-jar application/java-archive\napplication/javascript text/javascript\n",
        );
        db
    }

    fn ok(v: &Verdict) -> bool {
        v.refused.is_none()
    }

    #[test]
    fn lineage_walks_parents_and_aliases() {
        let db = db();
        let l = db.lineage("text/x-python");
        assert!(l.contains(&"application/x-executable".to_string()) && l.contains(&"text/plain".to_string()));
        assert!(db.lineage("application/x-ms-dos-executable").contains(&"application/x-executable".into()));
        assert!(db.lineage("Application/X-JAR").contains(&"application/zip".into()));
        // a loop in the data ends
        let mut bad = MimeDb::default();
        bad.add("a/b c/d\nc/d a/b\n", "");
        assert_eq!(bad.lineage("a/b").len(), 2);
    }

    #[test]
    fn documents_and_media_open() {
        let db = db();
        assert!(ok(&decide(&db, Some("application/pdf"), &["application/pdf", "application/pdf"])));
        assert!(ok(&decide(&db, Some("image/png"), &["application/octet-stream", "image/png"])));
        assert!(ok(&decide(&db, Some("text/plain"), &["text/plain"])));
        assert!(ok(&decide(&db, Some("text/markdown"), &["text/markdown", "text/plain"])));
        assert!(ok(&decide(&db, Some("video/mp4"), &[])));
        // containers agree with the formats built on them
        let docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
        assert!(ok(&decide(&db, Some(docx), &[docx, "application/zip"])));
        assert!(ok(&decide(&db, Some("image/svg+xml"), &["application/xml"])));
        assert!(ok(&decide(&db, Some("application/vnd.oasis.opendocument.text"), &[])));
    }

    #[test]
    fn programs_and_scripts_never_open() {
        let db = db();
        for t in ["application/x-msdownload", "application/x-dosexec", "application/x-ms-dos-executable", "application/x-msi", "application/java-archive", "application/x-jar",
            "application/x-desktop", "application/x-bat", "text/x-python", "text/x-shellscript", "application/x-shellscript", "application/x-executable",
            "application/x-wine-extension-vbs", "text/javascript", "application/json"]
        {
            let v = decide(&db, Some(t), &[]);
            assert!(!ok(&v), "{t}");
            assert!(v.refused.unwrap().contains("can run code"), "{t}");
        }
        // whatever the desktop's type, a dangerous view of the content wins
        let v = decide(&db, Some("text/plain"), &["text/plain", "application/x-dosexec"]);
        assert!(v.refused.unwrap().contains("application/x-dosexec"));
        assert!(!ok(&decide(&db, Some("image/png"), &[sniff(b"\x7fELF\x02\x01").unwrap()])));
        // .bat and .desktop are text, but text that runs
        assert!(!ok(&decide(&db, Some("application/x-bat"), &["text/plain"])));
    }

    #[test]
    fn other_types_and_mismatches_are_refused() {
        let db = db();
        // not a document, image, audio or video type
        assert!(!ok(&decide(&db, Some("application/zip"), &[])));
        assert!(!ok(&decide(&db, Some("application/x-ole-storage"), &[])));
        // nobody knows
        assert!(!ok(&decide(&db, None, &["image/png"])));
        assert!(!ok(&decide(&db, Some("application/octet-stream"), &[])));
        // the name says PDF, the content is an OLE file (an MSI, say)
        let v = decide(&db, Some("application/pdf"), &["application/pdf", "application/x-ole-storage"]);
        assert!(v.refused.unwrap().contains("content looks like application/x-ole-storage"));
        assert_eq!(decide(&db, Some("IMAGE/PNG"), &[]).mime, "image/png");
    }

    #[test]
    fn sniffing_finds_programs_by_content() {
        assert_eq!(sniff(b"MZ\x90\x00\x03"), Some("application/x-dosexec"));
        assert_eq!(sniff(b"\x7fELF\x02\x01\x01"), Some("application/x-executable"));
        assert_eq!(sniff(b"\xca\xfe\xba\xbe\x00"), Some("application/x-mach-binary"));
        assert_eq!(sniff(b"#!/bin/sh\necho hi\n"), Some("text/x-shellscript"));
        assert_eq!(sniff(b"\xef\xbb\xbf# a comment\n\n[Desktop Entry]\nExec=true\n"), Some("application/x-desktop"));
        assert_eq!(sniff(b"[Flatpak Ref]\nUrl=x\n"), Some("application/vnd.flatpak.ref"));
        assert_eq!(sniff(b"PK\x03\x04....META-INF/MANIFEST.MF...."), Some("application/java-archive"));
        assert_eq!(sniff(b"PK\x03\x04....mimetypeapplication/vnd.oasis.opendocument.text"), None);
        assert_eq!(sniff(b"<?xml version=\"1.0\"?>\n<jnlp spec=\"1.0+\">"), Some("application/x-java-jnlp-file"));
        assert_eq!(sniff(b"<html><HTA:APPLICATION ID=x>"), Some("application/hta"));
        let reg: Vec<u8> = b"\xff\xfe".iter().copied().chain("Windows Registry Editor Version 5.00\r\n".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(sniff(&reg), Some("text/x-ms-regedit"));
        assert_eq!(sniff(b"!<arch>\ndebian-binary   "), Some("application/vnd.debian.binary-package"));
        for harmless in [&b"%PDF-1.7\n"[..], b"\x89PNG\r\n\x1a\n", b"hello world\n", b"", b"a [Desktop Entry] in a sentence"] {
            assert_eq!(sniff(harmless), None, "{harmless:?}");
        }
        for t in DENY {
            assert!(is_denied(t));
        }
    }

    #[test]
    fn mime_strings_from_tools() {
        assert_eq!(mime_like(" text/plain\n"), Some("text/plain".into()));
        assert_eq!(mime_like("application/vnd.ms-excel.sheet.macroEnabled.12"), Some("application/vnd.ms-excel.sheet.macroenabled.12".into()));
        assert_eq!(mime_like("error: no such file"), None);
        assert_eq!(mime_like(""), None);
        assert_eq!(mime_like("a/b c"), None);
    }

    /// Windows goes by the extension: documents and media open, programs, scripts and
    /// unknown types don't, and content that is a program is refused whatever its name.
    #[test]
    fn windows_opens_by_extension() {
        let pe: &[u8] = b"MZ\x90\x00\x03\x00\x00\x00";
        let cases: [(&str, Option<&str>, bool); 13] = [
            ("report.PDF", None, true),
            ("notes.txt", None, true),
            ("photo.jpeg", None, true),
            ("song.mp3", None, true),
            ("sheet.xlsx", None, true),
            ("notes.txt", sniff(pe), false),
            ("setup.exe", None, false),
            ("run.bat", None, false),
            ("tool.js", None, false),
            ("macro.docm", None, false),
            ("script.ps1", None, false),
            ("no-extension", None, false),
            ("archive.zip", None, false),
        ];
        let db = MimeDb::default();
        for (name, sniffed, want) in cases {
            let v = decide(&db, windows_type(Path::new(name)), &sniffed.into_iter().collect::<Vec<_>>());
            assert_eq!(v.refused.is_none(), want, "{name}: {v:?}");
        }
        assert!(decide(&db, windows_type(Path::new("run.cmd")), &[]).refused.unwrap().contains("can run code"));
        // every type the list opens is one the policy allows
        assert!(WINDOWS_TYPES.iter().all(|(_, t)| is_allowed(t) && !is_denied(t)));
        assert!(WINDOWS_RUNS.iter().all(|(_, t)| is_denied(t)));
    }

    /// Asks this machine's real tools about harmless files. The files are only queried,
    /// never opened or run. Skipped when the desktop tools aren't installed.
    #[tokio::test]
    async fn classifies_like_the_desktop() {
        if std::process::Command::new("xdg-mime").arg("--version").output().is_err() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let pe: Vec<u8> = [&b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xff\xff\x00\x00"[..], &[0u8; 200]].concat();
        let cases: [(&str, &[u8], bool); 10] = [
            ("notes.txt", b"hello world\n", true),
            ("report.pdf", b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n", true),
            ("photo.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR", true),
            ("pe.txt", &pe, false),
            ("pe", &pe, false),
            ("setup.exe", b"hello\n", false),
            ("app.jar", b"hello\n", false),
            ("x.desktop", b"hello\n", false),
            ("run.sh", b"echo hi\n", false),
            ("launcher", b"[Desktop Entry]\nType=Application\nExec=true\n", false),
        ];
        for (name, bytes, want) in cases {
            let p = d.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            let v = classify(&p, sniff(bytes)).await;
            assert_eq!(v.refused.is_none(), want, "{name}: {v:?}");
        }
    }
}
