//! Terminal session logging: a copy of a terminal's output written to a file.
//!
//! The terminal's output path only hands chunks to a channel; a dedicated thread does the
//! (buffered) file writes, so a slow disk never stalls the terminal. In plain mode the
//! escape sequences are stripped and CRLF becomes LF, giving a readable text log.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use crate::error::{Error, Result};

/// How often buffered log data is flushed to disk while output keeps coming.
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// Output chunks waiting for the writer. When the disk can't keep up, further output is
/// left out of the log (never slowing the terminal down) and a note in the log says so.
const QUEUE: usize = 1024;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// An active log for one terminal. Dropping it flushes and closes the file.
pub struct LogTap {
    pub path: String,
    /// Tells this log apart from a later one on the same terminal.
    pub id: u64,
    tx: mpsc::SyncSender<Vec<u8>>,
    dropped: Arc<AtomicU64>,
}

impl LogTap {
    /// Creates (or truncates) `path` with owner-only permissions and starts the writer.
    /// When writing fails the writer stops and `on_error(id, message)` runs (on its
    /// thread), so the caller can end the log and tell the user.
    pub fn start(path: &str, plain: bool, on_error: impl FnOnce(u64, String) + Send + 'static) -> Result<LogTap> {
        if path.trim().is_empty() {
            return Err(Error::Invalid("Choose a file for the log".into()));
        }
        let file = open_log_file(Path::new(path))?;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dropped = Arc::new(AtomicU64::new(0));
        let lost = dropped.clone();
        std::thread::Builder::new()
            .name("wm-term-log".into())
            .spawn(move || {
                let mut w = std::io::BufWriter::with_capacity(64 * 1024, file);
                let mut strip = plain.then(Stripper::default);
                let mut out = Vec::new();
                let res: std::io::Result<()> = (|| {
                    loop {
                        match rx.recv_timeout(FLUSH_EVERY) {
                            Ok(chunk) => {
                                let n = lost.swap(0, Ordering::Relaxed);
                                if n > 0 {
                                    write!(w, "\n[watermelon] {n} bytes of output are missing here: the disk was too slow\n")?;
                                }
                                let bytes = match strip.as_mut() {
                                    Some(s) => {
                                        out.clear();
                                        s.feed(&chunk, &mut out);
                                        &out[..]
                                    }
                                    None => &chunk[..],
                                };
                                w.write_all(bytes)?;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => w.flush()?,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    if let Some(s) = strip.as_mut() {
                        out.clear();
                        s.finish(&mut out);
                        w.write_all(&out)?;
                    }
                    w.flush()
                })();
                if let Err(e) = res {
                    on_error(id, e.to_string());
                }
            })
            .map_err(|e| Error::Other(format!("could not start the log writer: {e}")))?;
        Ok(LogTap { path: path.to_string(), id, tx, dropped })
    }

    /// Never blocks: the chunk is queued for the writer thread, or counted as missing
    /// when the queue is full.
    pub fn write(&self, chunk: &[u8]) {
        if let Err(mpsc::TrySendError::Full(c)) = self.tx.try_send(chunk.to_vec()) {
            self.dropped.fetch_add(c.len() as u64, Ordering::Relaxed);
        }
    }
}

/// Opens the log file for writing: owner-only, emptied. Only a regular file of the user's
/// own is written. A symlink there (to someone else's file, or to one of ours elsewhere)
/// is refused, and so are FIFOs and devices, which could block the writer or reach
/// hardware. The checks are made on the opened file itself (O_NOFOLLOW, then fstat), so
/// the path can't be swapped in between, and the file is truncated only after them.
#[cfg(unix)]
fn open_log_file(p: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    let refused = || Error::Invalid("The log can only be written to a regular file of yours".into());
    // A device or FIFO is never even opened: that alone can block or have effects.
    let existed = match std::fs::symlink_metadata(p) {
        Ok(m) if !m.file_type().is_file() => return Err(refused()),
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY);
    // A new file is created exclusively (O_EXCL), so it is surely the one made here and
    // can be removed again if the checks below refuse it (FUSE or CIFS may give it
    // another owner): a refusal leaves no empty file behind.
    if !existed {
        opts.create_new(true);
    }
    let file = opts.open(p).map_err(|e| if e.raw_os_error() == Some(libc::ELOOP) { refused() } else { e.into() })?;
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if !meta.file_type().is_file() || meta.uid() != unsafe { libc::geteuid() } {
        drop(file);
        if !existed {
            let _ = std::fs::remove_file(p);
        }
        return Err(refused());
    }
    // SAFETY: fcntl on a descriptor `file` owns, only changing its status flags.
    unsafe {
        let fd = file.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    // an existing file keeps its old mode when truncated
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.set_len(0)?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_log_file(p: &Path) -> Result<std::fs::File> {
    Ok(std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(p)?)
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    #[default]
    Text,
    /// After ESC.
    Esc,
    /// ESC followed by intermediate bytes (charset selection and friends).
    EscInter,
    /// Control sequence: ESC [ params intermediates final.
    Csi,
    /// OSC / DCS / SOS / PM / APC payload, ended by BEL (OSC) or ST (ESC \).
    Str,
    /// ESC seen inside a string: `\` ends it.
    StrEsc,
}

/// Removes ANSI/VT escape sequences (CSI, OSC, DCS, charset selection, …) and other
/// control characters, and turns CRLF into LF. Sequences may be split across chunks.
#[derive(Default)]
pub struct Stripper {
    state: State,
    pending_cr: bool,
}

impl Stripper {
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) {
        for &b in input {
            self.state = match self.state {
                State::Text => match b {
                    0x1b => State::Esc,
                    // (several CRs in a row move the cursor no further than one)
                    b'\r' => {
                        self.pending_cr = true;
                        State::Text
                    }
                    b'\n' | b'\t' => {
                        self.emit(b, out);
                        State::Text
                    }
                    // other C0 controls and DEL (BEL, backspace, shift in/out…)
                    0x00..=0x1f | 0x7f => State::Text,
                    _ => {
                        self.emit(b, out);
                        State::Text
                    }
                },
                State::Esc => match b {
                    b'[' => State::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => State::Str,
                    0x1b => State::Esc,
                    0x20..=0x2f => State::EscInter,
                    _ => State::Text,
                },
                State::EscInter => match b {
                    0x20..=0x2f => State::EscInter,
                    0x1b => State::Esc,
                    _ => State::Text,
                },
                State::Csi => match b {
                    0x40..=0x7e => State::Text,
                    0x1b => State::Esc,
                    _ => State::Csi,
                },
                State::Str => match b {
                    0x07 => State::Text,
                    0x1b => State::StrEsc,
                    _ => State::Str,
                },
                State::StrEsc => match b {
                    b'\\' => State::Text,
                    0x1b => State::StrEsc,
                    _ => State::Str,
                },
            };
        }
    }

    /// Emits a carriage return still held back at the end of the output.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.pending_cr) {
            out.push(b'\r');
        }
    }

    fn emit(&mut self, b: u8, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.pending_cr) && b != b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
}

/// Plain text of a terminal byte stream (tests, one-shot use).
pub fn strip_to_plain(input: &[u8]) -> Vec<u8> {
    let mut s = Stripper::default();
    let mut out = Vec::new();
    s.feed(input, &mut out);
    s.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escape_sequences_and_normalizes_newlines() {
        let raw = b"\x1b]0;user@host: ~\x07\x1b[1;32mok\x1b[0m done\r\n\x1b[?2004hprompt$ \x1b(B\x1b[K\x1b]7;file://h/tmp\x1b\\next\r\nbell\x07!\r\n";
        assert_eq!(String::from_utf8(strip_to_plain(raw)).unwrap(), "ok done\nprompt$ next\nbell!\n");
    }

    #[test]
    fn sequences_split_across_chunks() {
        let mut s = Stripper::default();
        let mut out = Vec::new();
        for part in [&b"a\x1b"[..], b"[3", b"1mred\x1b]13", b"3;D;0\x07\r", b"\nb\r", b"x"] {
            s.feed(part, &mut out);
        }
        s.finish(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "ared\nb\rx");
    }

    #[test]
    fn carriage_return_through_erased_sequences() {
        // "\r\x1b[K\n" is still one line break; a lone CR (progress bars) is kept.
        assert_eq!(strip_to_plain(b"10%\r\x1b[K\n"), b"10%\n");
        assert_eq!(strip_to_plain(b"10%\r20%"), b"10%\r20%");
        assert_eq!(strip_to_plain(b"a\r\r\nb\r\rc"), b"a\nb\rc");
        assert_eq!(strip_to_plain("naïve ✓\r\n".as_bytes()), "naïve ✓\n".as_bytes());
    }

    #[test]
    fn log_file_is_private_and_plain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.log");
        std::fs::write(&path, "old contents").unwrap();
        let tap = LogTap::start(&path.display().to_string(), true, |_, e| panic!("{e}")).unwrap();
        tap.write(b"\x1b[1mhello\x1b[0m\r\n");
        tap.write(b"world\r\n");
        drop(tap);
        // the writer thread flushes on close
        let start = std::time::Instant::now();
        loop {
            let text = std::fs::read_to_string(&path).unwrap();
            if text == "hello\nworld\n" {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "log contents: {text:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    /// A new log is created exclusively and owner-only; an existing one of ours is reused.
    /// (The removal of a refused new file needs a filesystem that hands it to another
    /// owner, so it is exercised by hand on FUSE/CIFS, not here.)
    #[cfg(unix)]
    #[test]
    fn new_logs_are_created_exclusively() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.log");
        drop(open_log_file(&path).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(&path, "old").unwrap();
        drop(open_log_file(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "", "reused and emptied");
        // nothing is left where opening fails
        let missing = dir.path().join("no-such-folder/x.log");
        assert!(open_log_file(&missing).is_err());
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn log_refuses_symlinks_fifos_and_devices() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("precious");
        std::fs::write(&target, "keep me").unwrap();
        let link = dir.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let fifo = dir.path().join("fifo.log");
        let c = std::ffi::CString::new(fifo.display().to_string()).unwrap();
        // SAFETY: mkfifo with a valid, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        for p in [link.display().to_string(), fifo.display().to_string(), "/dev/null".to_string()] {
            let r = LogTap::start(&p, true, |_, _| {});
            assert!(matches!(r, Err(Error::Invalid(_))), "{p} was accepted");
        }
        // the symlink's target was neither truncated nor re-permissioned
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
    }
}
