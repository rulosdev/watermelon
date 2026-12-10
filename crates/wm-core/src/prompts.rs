//! Questions the core has to ask a human: "trust this host key?", "password?".
//!
//! The core emits a prompt event and waits on a oneshot channel. Secrets and trust
//! decisions (passwords, the vault's own questions, secrets shown once, host keys, secure
//! choices) are answered in the isolated prompt window, which the app layer opens per
//! prompt id. The main window only learns that such a prompt is open. Ordinary choices
//! (transfer conflicts, "run on production?") stay in the main window.
//!
//! Answers are checked here, not only in the UI: a host key is replaced only after the
//! host name was typed, a changed key is never "trusted", and a choice the prompt didn't
//! offer counts as its default.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::error::{Error, Result, invalid};
use crate::events::{Event, EventSink};
use crate::model::new_id;
use crate::texts::{Said, Texts};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);
/// The unlock window may wait for a user who stepped away: when they come back and type
/// the password, it must land there, not in the main window.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyPrompt {
    pub prompt_id: String,
    pub host_id: Option<String>,
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub randomart: String,
    /// "new" (nothing known about this host), "newType" (the host is known, but only with
    /// other key types: see `known`) or "changed".
    pub kind: String,
    pub saved_algorithm: Option<String>,
    pub saved_fingerprint: Option<String>,
    pub saved_at: Option<i64>,
    /// The keys already trusted for this host and port (for "newType").
    pub known: Vec<KnownKey>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KnownKey {
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum HostKeyDecision {
    /// Trust a new key and continue.
    Trust,
    /// Do not connect.
    Reject,
    /// Replace a changed key (only after the user typed the host name).
    Replace,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PromptField {
    pub label: String,
    pub echo: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AuthPrompt {
    pub prompt_id: String,
    /// "password" | "passphrase" | "keyboardInteractive" | "newPassphrase" | "sudo" | "backupPassword"
    pub kind: String,
    pub title: String,
    pub host: Option<String>,
    pub user: Option<String>,
    pub key_name: Option<String>,
    pub instructions: String,
    pub fields: Vec<PromptField>,
    pub can_remember: bool,
    /// Shown when a previous answer was wrong.
    pub error: Option<String>,
    /// Text the server chose (a keyboard-interactive name and instructions), already
    /// cleaned of control and invisible characters. The prompt window shows it in a box
    /// marked as coming from the server; the title above stays app-written.
    pub server_message: Option<String>,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub primary: bool,
    pub danger: bool,
}

/// A question with buttons (confirmations, transfer conflicts).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChoicePrompt {
    pub prompt_id: String,
    pub title: String,
    pub message: String,
    pub choices: Vec<Choice>,
    /// Returned when the prompt times out or is dismissed, and for an answer that isn't
    /// one of `choices`.
    pub default_choice: String,
    /// A trust decision (agent use, a host's keys…): asked in the isolated prompt window,
    /// which the main window can't answer for the user. Ordinary choices stay in the main
    /// window.
    pub secure: bool,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

/// A question about the vault itself, asked in the secure window. The answers are the
/// fields its kind implies, in this order:
/// - "unlock", "confirm": the master password
/// - "create": the new master password, then the same again
/// - "change": the current password, the new one, the new one again
/// - "recover": the recovery key, the new password, the new password again
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct VaultPrompt {
    pub prompt_id: String,
    pub kind: String,
    pub title: String,
    pub message: String,
    /// The profile whose vault this is.
    pub profile: Option<String>,
    /// Why the previous answer was refused (the window shows it and shakes).
    pub error: Option<String>,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

/// One-field entry in the secure window, for example a sync join code.
#[derive(Clone, Debug, Default)]
pub struct TextPrompt {
    pub title: String,
    pub message: String,
    pub label: String,
    pub placeholder: String,
    /// Masked like a password.
    pub secret: bool,
    /// The keys the UI translates the text by (see `texts`).
    pub tr: Texts,
}

/// A secret shown once in the secure window (a recovery key, a pairing code): large
/// monospace groups, a Copy button that uses the native clipboard marked as sensitive,
/// and an optional QR code.
#[derive(Clone)]
pub struct SecretView {
    pub title: String,
    pub message: String,
    pub secret: Zeroizing<String>,
    /// An SVG drawn by the core (no scripts, no external references).
    pub qr_svg: Option<String>,
    /// When set, Done stays disabled until this box is ticked ("I saved it…").
    pub ack_label: Option<String>,
    /// The keys the UI translates the text by (see `texts`).
    pub tr: Texts,
}

impl std::fmt::Debug for SecretView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretView").field("title", &self.title).field("secret", &"<redacted>").finish_non_exhaustive()
    }
}

/// What the main window is told about a vault, text or secret prompt: enough to say
/// "answer in the Watermelon window" and to bring that window forward. Never a secret.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PromptNotice {
    pub prompt_id: String,
    /// The vault prompt's kind ("unlock", "create", "change", "recover", "confirm"),
    /// "text" or "secret".
    pub kind: String,
    pub title: String,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TextView {
    pub prompt_id: String,
    pub title: String,
    pub message: String,
    pub label: String,
    pub placeholder: String,
    pub secret: bool,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SecretShown {
    pub prompt_id: String,
    pub title: String,
    pub message: String,
    #[serde(serialize_with = "expose_secret")]
    pub secret: Zeroizing<String>,
    pub qr_svg: Option<String>,
    pub ack_label: Option<String>,
    /// The keys the UI translates the text by (see `texts`).
    #[serde(skip_serializing_if = "Texts::is_empty")]
    pub tr: Texts,
}

impl std::fmt::Debug for SecretShown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretShown").field("prompt_id", &self.prompt_id).field("secret", &"<redacted>").finish_non_exhaustive()
    }
}

/// Serializes the secret without an extra plain copy (only the prompt window gets it).
fn expose_secret<S: Serializer>(s: &Zeroizing<String>, ser: S) -> std::result::Result<S::Ok, S::Error> {
    ser.serialize_str(s)
}

/// What a prompt window renders (`prompt_get`), tagged by `type`.
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PromptView {
    Auth(AuthPrompt),
    Vault(VaultPrompt),
    Text(TextView),
    Secret(SecretShown),
    HostKey(HostKeyPrompt),
    Choice(ChoicePrompt),
}

pub struct AuthAnswer {
    pub answers: Vec<Zeroizing<String>>,
    pub remember: bool,
}

enum Reply {
    HostKey(oneshot::Sender<HostKeyDecision>),
    /// Auth, vault and text prompts: one value per field.
    Fields(oneshot::Sender<Option<AuthAnswer>>),
    Choice(oneshot::Sender<String>),
    /// A shown secret: acknowledged or not.
    Ack(oneshot::Sender<bool>),
}

struct Pending {
    view: PromptView,
    reply: Reply,
}

/// Why a prompt ended without an answer, when the user didn't simply close it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    /// Its window could not be opened (the reason).
    WindowFailed(String),
    /// "Forgot your password?" in the unlock window.
    ForgotPassword,
}

#[derive(Default)]
pub struct Prompts {
    pending: Mutex<HashMap<String, Pending>>,
    endings: Mutex<HashMap<String, Ending>>,
}

/// One conversation in one prompt window: every question asked through it uses the same
/// prompt id, so a wrong password is asked again in the window that is already open
/// (the app layer refreshes it instead of opening another). When the session ends,
/// however it ends (answered, timed out, or the waiting future dropped), the prompt is
/// removed and the UI is told it is gone, which closes the window.
pub struct PromptSession<'a> {
    prompts: &'a Prompts,
    sink: &'a dyn EventSink,
    id: String,
}

impl Drop for PromptSession<'_> {
    fn drop(&mut self) {
        self.prompts.lock().remove(&self.id);
        self.prompts.endings().remove(&self.id);
        self.sink.emit(Event::PromptClosed { prompt_id: std::mem::take(&mut self.id) });
    }
}

impl PromptSession<'_> {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Why the last question ended without an answer, if not simply closed or timed out.
    pub fn ending(&self) -> Option<Ending> {
        self.prompts.endings().remove(&self.id)
    }

    /// Asks a vault question (see [`VaultPrompt`]); None when cancelled or timed out.
    pub async fn ask_vault(&self, mut prompt: VaultPrompt) -> Option<AuthAnswer> {
        prompt.prompt_id = self.id.clone();
        let notice = PromptNotice { prompt_id: self.id.clone(), kind: prompt.kind.clone(), title: prompt.title.clone(), tr: title_only(&prompt.tr) };
        let timeout = if prompt.kind == "unlock" { UNLOCK_TIMEOUT } else { PROMPT_TIMEOUT };
        self.wait_for(timeout, PromptView::Vault(prompt), Reply::Fields, Event::SecurePrompt(notice)).await.flatten()
    }

    /// Shows a secret; true when the user acknowledged it.
    pub async fn show_secret(&self, view: SecretView) -> bool {
        let notice = PromptNotice { prompt_id: self.id.clone(), kind: "secret".into(), title: view.title.clone(), tr: title_only(&view.tr) };
        let shown = SecretShown { prompt_id: self.id.clone(), title: view.title, message: view.message, secret: view.secret, qr_svg: view.qr_svg, ack_label: view.ack_label, tr: view.tr };
        self.wait(PromptView::Secret(shown), Reply::Ack, Event::SecurePrompt(notice)).await.unwrap_or(false)
    }

    /// Registers the question, tells the UI, and waits for the answer (None on timeout or
    /// when the answering side went away).
    async fn wait<T>(&self, view: PromptView, reply: fn(oneshot::Sender<T>) -> Reply, event: Event) -> Option<T> {
        self.wait_for(PROMPT_TIMEOUT, view, reply, event).await
    }

    async fn wait_for<T>(&self, timeout: Duration, view: PromptView, reply: fn(oneshot::Sender<T>) -> Reply, event: Event) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.prompts.lock().insert(self.id.clone(), Pending { view, reply: reply(tx) });
        self.sink.emit(event);
        tokio::time::timeout(timeout, rx).await.ok().and_then(|r| r.ok())
    }
}

impl Prompts {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn endings(&self) -> std::sync::MutexGuard<'_, HashMap<String, Ending>> {
        self.endings.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts a conversation in a new prompt window (see [`PromptSession`]).
    pub fn session<'a>(&'a self, sink: &'a dyn EventSink) -> PromptSession<'a> {
        PromptSession { prompts: self, sink, id: new_id() }
    }

    pub async fn ask_host_key(&self, sink: &dyn EventSink, mut prompt: HostKeyPrompt) -> HostKeyDecision {
        let s = self.session(sink);
        prompt.prompt_id = s.id.clone();
        let event = Event::HostKeyPrompt(prompt.clone());
        s.wait(PromptView::HostKey(prompt), Reply::HostKey, event).await.unwrap_or(HostKeyDecision::Reject)
    }

    pub async fn ask_auth(&self, sink: &dyn EventSink, mut prompt: AuthPrompt) -> Option<AuthAnswer> {
        let s = self.session(sink);
        prompt.prompt_id = s.id.clone();
        let event = Event::AuthPrompt(prompt.clone());
        s.wait(PromptView::Auth(prompt), Reply::Fields, event).await.flatten()
    }

    /// `secure: true` asks in the prompt window, otherwise in the main window.
    pub async fn ask_choice(&self, sink: &dyn EventSink, mut prompt: ChoicePrompt) -> String {
        let s = self.session(sink);
        prompt.prompt_id = s.id.clone();
        let default = prompt.default_choice.clone();
        let event = Event::ChoicePrompt(prompt.clone());
        s.wait(PromptView::Choice(prompt), Reply::Choice, event).await.unwrap_or(default)
    }

    /// Shows a secret in the secure window: true when the user acknowledged it (ticked the
    /// box, if there is one, and pressed Done); false when dismissed or timed out.
    pub async fn show_secret(&self, sink: &dyn EventSink, view: SecretView) -> bool {
        self.session(sink).show_secret(view).await
    }

    /// Asks for one value in the secure window. None when cancelled or timed out.
    pub async fn ask_text(&self, sink: &dyn EventSink, prompt: TextPrompt) -> Option<Zeroizing<String>> {
        let s = self.session(sink);
        let notice = PromptNotice { prompt_id: s.id.clone(), kind: "text".into(), title: prompt.title.clone(), tr: title_only(&prompt.tr) };
        let view = TextView {
            prompt_id: s.id.clone(),
            title: prompt.title,
            message: prompt.message,
            label: prompt.label,
            placeholder: prompt.placeholder,
            secret: prompt.secret,
            tr: prompt.tr,
        };
        let answer = s.wait(PromptView::Text(view), Reply::Fields, Event::SecurePrompt(notice)).await.flatten()?;
        answer.answers.into_iter().next()
    }

    /// Removes a pending prompt after `check` accepted it; on refusal it stays open for
    /// the right answer. Checked and removed under one lock, so two answers can't race.
    fn take_if(&self, prompt_id: &str, check: impl FnOnce(&Pending) -> Result<()>) -> Result<Pending> {
        let mut g = self.lock();
        let p = g.get(prompt_id).ok_or_else(|| Error::NotFound("prompt".into()))?;
        check(p)?;
        g.remove(prompt_id).ok_or_else(|| Error::NotFound("prompt".into()))
    }

    /// Answers a choice. A choice that wasn't offered counts as the default. For trusted
    /// callers (the core, tests); the app checks which window answers with
    /// [`Prompts::respond_choice_in`].
    pub fn respond_choice(&self, prompt_id: &str, choice: &str) -> Result<()> {
        let p = self.take_if(prompt_id, |p| match &p.reply {
            Reply::Choice(_) => Ok(()),
            _ => Err(invalid("not a choice prompt")),
        })?;
        if let (PromptView::Choice(c), Reply::Choice(tx)) = (p.view, p.reply) {
            let picked = if c.choices.iter().any(|x| x.id == choice) { choice.to_string() } else { c.default_choice };
            let _ = tx.send(picked);
        }
        Ok(())
    }

    /// Like [`Prompts::respond_choice`], from a window: the main window may answer only
    /// ordinary choices, a prompt window only secure ones.
    pub fn respond_choice_in(&self, prompt_id: &str, choice: &str, secure_window: bool) -> Result<()> {
        let secure = match self.lock().get(prompt_id).map(|p| &p.view) {
            Some(PromptView::Choice(c)) => c.secure,
            Some(_) => return Err(invalid("not a choice prompt")),
            None => return Err(Error::NotFound("prompt".into())),
        };
        if secure != secure_window {
            return Err(invalid(if secure { "This question can only be answered in the Watermelon prompt window" } else { "This question belongs to the main window" }));
        }
        // The kind of a prompt id never changes, so checking first is safe.
        self.respond_choice(prompt_id, choice)
    }

    /// Answers a host-key prompt. Enforced here, whatever the UI did:
    /// - Replace only for a changed key, and only when `confirm` is the host name
    ///   (trimmed, any case);
    /// - a changed key is never simply trusted;
    /// - a new key type for a known server needs `acknowledged` ("I compared the
    ///   fingerprint").
    ///
    /// A refused answer leaves the prompt open.
    pub fn respond_host_key(&self, prompt_id: &str, decision: HostKeyDecision, confirm: Option<&str>, acknowledged: bool) -> Result<()> {
        let p = self.take_if(prompt_id, |p| match (&p.view, &p.reply) {
            (PromptView::HostKey(hk), Reply::HostKey(_)) => check_host_key_answer(hk, decision, confirm, acknowledged),
            _ => Err(invalid("not a host key prompt")),
        })?;
        if let Reply::HostKey(tx) = p.reply {
            let _ = tx.send(decision);
        }
        Ok(())
    }

    /// Answers an authentication, vault or text prompt (`None` cancels it).
    pub fn respond_auth(&self, prompt_id: &str, answer: Option<AuthAnswer>) -> Result<()> {
        let p = self.take_if(prompt_id, |p| match &p.reply {
            Reply::Fields(_) => Ok(()),
            _ => Err(invalid("not an authentication prompt")),
        })?;
        if let Reply::Fields(tx) = p.reply {
            let _ = tx.send(answer);
        }
        Ok(())
    }

    /// Closes a shown secret: `acknowledged` when the user pressed Done (after ticking
    /// the box, if there is one), false when dismissed.
    pub fn respond_secret(&self, prompt_id: &str, acknowledged: bool) -> Result<()> {
        let p = self.take_if(prompt_id, |p| match &p.reply {
            Reply::Ack(_) => Ok(()),
            _ => Err(invalid("not a secret prompt")),
        })?;
        if let Reply::Ack(tx) = p.reply {
            let _ = tx.send(acknowledged);
        }
        Ok(())
    }

    /// The secret of an open secret prompt, for the native clipboard.
    pub fn secret(&self, prompt_id: &str) -> Option<Zeroizing<String>> {
        match self.lock().get(prompt_id).map(|p| &p.view) {
            Some(PromptView::Secret(s)) => Some(s.secret.clone()),
            _ => None,
        }
    }

    /// What the prompt window of `prompt_id` shows. Ordinary choices have no window.
    pub fn view(&self, prompt_id: &str) -> Option<PromptView> {
        match self.lock().get(prompt_id).map(|p| &p.view) {
            Some(PromptView::Choice(c)) if !c.secure => None,
            Some(v) => Some(v.clone()),
            None => None,
        }
    }

    pub fn auth_prompt(&self, prompt_id: &str) -> Option<AuthPrompt> {
        match self.lock().get(prompt_id).map(|p| &p.view) {
            Some(PromptView::Auth(p)) => Some(p.clone()),
            _ => None,
        }
    }

    /// Ends an open prompt without an answer and says why: the asking side gets the safe
    /// default and can read the reason (`PromptSession::ending`).
    pub fn end(&self, prompt_id: &str, ending: Ending) {
        if self.lock().contains_key(prompt_id) {
            self.endings().insert(prompt_id.to_string(), ending);
            self.cancel(prompt_id);
        }
    }

    /// "Forgot your password?" in the unlock window: ends that question so the main window
    /// can offer the recovery key or starting over.
    pub fn forgot_password(&self, prompt_id: &str) -> Result<()> {
        match self.lock().get(prompt_id).map(|p| &p.view) {
            Some(PromptView::Vault(v)) if v.kind == "unlock" => {}
            Some(_) => return Err(invalid("not an unlock prompt")),
            None => return Err(Error::NotFound("prompt".into())),
        }
        self.end(prompt_id, Ending::ForgotPassword);
        Ok(())
    }

    /// A vault question or a shown secret is open. Auto-lock waits for it: locking would
    /// close it under the user's hands.
    pub fn vault_prompt_open(&self) -> bool {
        self.lock().values().any(|p| matches!(p.view, PromptView::Vault(_) | PromptView::Secret(_)))
    }

    /// Whether `prompt_id` is still waiting for an answer.
    pub fn is_open(&self, prompt_id: &str) -> bool {
        self.lock().contains_key(prompt_id)
    }

    /// Answers one open prompt with its safe default ("no", Reject, cancel). The session
    /// that asked it is still the one that closes its window.
    pub fn cancel(&self, prompt_id: &str) {
        let taken = self.lock().remove(prompt_id);
        if let Some(p) = taken {
            answer_default(p);
        }
    }

    /// Answers every open prompt with "no" (used when the vault locks) and closes them in
    /// the UI.
    pub fn cancel_all(&self, sink: &dyn EventSink) {
        let drained: Vec<(String, Pending)> = self.lock().drain().collect();
        for (id, p) in drained {
            answer_default(p);
            sink.emit(Event::PromptClosed { prompt_id: id });
        }
    }
}

fn answer_default(p: Pending) {
    match p.reply {
        Reply::HostKey(tx) => {
            let _ = tx.send(HostKeyDecision::Reject);
        }
        Reply::Fields(tx) => {
            let _ = tx.send(None);
        }
        Reply::Choice(tx) => {
            let default = match p.view {
                PromptView::Choice(c) => c.default_choice,
                _ => String::new(),
            };
            let _ = tx.send(default);
        }
        Reply::Ack(tx) => {
            let _ = tx.send(false);
        }
    }
}

/// The rules of [`Prompts::respond_host_key`].
fn check_host_key_answer(p: &HostKeyPrompt, decision: HostKeyDecision, confirm: Option<&str>, acknowledged: bool) -> Result<()> {
    let changed = p.kind == "changed";
    match decision {
        HostKeyDecision::Reject => Ok(()),
        HostKeyDecision::Trust if changed => Err(invalid("A changed host key can only be replaced, after typing the host name")),
        HostKeyDecision::Trust if p.kind == "newType" && !acknowledged => Err(invalid("Confirm that you compared the new fingerprint first")),
        HostKeyDecision::Trust => Ok(()),
        HostKeyDecision::Replace if !changed => Err(invalid("Only a changed host key can be replaced")),
        HostKeyDecision::Replace => {
            let typed = confirm.unwrap_or_default().trim().to_lowercase();
            if !typed.is_empty() && typed == p.host.trim().to_lowercase() { Ok(()) } else { Err(invalid("Type the host name exactly to replace its key")) }
        }
    }
}

/// The title's key alone, for the main window's "answer in the Watermelon window" notice.
fn title_only(tr: &Texts) -> Texts {
    Texts(tr.0.iter().filter(|(k, _)| k.as_str() == "title").map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Yes/no confirmation in the main window. Defaults to "no" when dismissed or timed out.
/// `title`, `message` and `action` are English text with their keys (see `texts`).
pub async fn confirm(core: &crate::core::Core, title: Said, message: Said, action: Said) -> bool {
    let tr = Texts::new().said("title", Some(&title)).said("message", Some(&message)).said("choice.yes", Some(&action)).with("choice.no", "common.actions.cancel", &[]);
    let prompt = ChoicePrompt {
        prompt_id: String::new(),
        title: title.text,
        message: message.text,
        choices: vec![
            Choice { id: "no".into(), label: "Cancel".into(), primary: false, danger: false },
            Choice { id: "yes".into(), label: action.text, primary: true, danger: false },
        ],
        default_choice: "no".into(),
        secure: false,
        tr,
    };
    core.prompts.ask_choice(core.sink.as_ref(), prompt).await == "yes"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::VecSink;

    fn closed(sink: &VecSink) -> usize {
        sink.0.lock().unwrap().iter().filter(|e| matches!(e, Event::PromptClosed { .. })).count()
    }

    fn auth_prompt() -> AuthPrompt {
        AuthPrompt {
            prompt_id: String::new(),
            kind: "password".into(),
            title: "t".into(),
            host: None,
            user: None,
            key_name: None,
            instructions: String::new(),
            fields: vec![],
            can_remember: false,
            error: None,
            server_message: None,
            tr: Texts::new(),
        }
    }

    fn host_key_prompt(kind: &str) -> HostKeyPrompt {
        HostKeyPrompt {
            prompt_id: String::new(),
            host_id: None,
            host: "Build.Example.org".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:x".into(),
            randomart: String::new(),
            kind: kind.into(),
            saved_algorithm: None,
            saved_fingerprint: None,
            saved_at: None,
            known: vec![],
        }
    }

    fn choice_prompt(secure: bool) -> ChoicePrompt {
        ChoicePrompt {
            prompt_id: String::new(),
            title: "t".into(),
            message: "m".into(),
            choices: vec![
                Choice { id: "deny".into(), label: "Deny".into(), primary: false, danger: false },
                Choice { id: "once".into(), label: "Allow once".into(), primary: true, danger: false },
            ],
            default_choice: "deny".into(),
            secure,
            tr: Texts::new(),
        }
    }

    /// Waits until exactly one prompt is open and returns its id.
    async fn open_id(prompts: &Prompts) -> String {
        for _ in 0..200 {
            if let Some(id) = prompts.lock().keys().next().cloned() {
                return id;
            }
            tokio::task::yield_now().await;
        }
        panic!("no prompt opened");
    }

    #[tokio::test]
    async fn abandoned_prompts_are_closed() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        // The waiting side gives up (an authentication timeout drops the future).
        let r = tokio::time::timeout(Duration::from_millis(20), prompts.ask_auth(&sink, auth_prompt())).await;
        assert!(r.is_err());
        assert!(prompts.lock().is_empty());
        assert_eq!(closed(&sink), 1);
        // Locking answers and closes the open ones.
        let ask = prompts.ask_auth(&sink, auth_prompt());
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        prompts.cancel_all(&sink);
        assert!(ask.await.is_none());
        assert!(closed(&sink) >= 2);
    }

    /// Answering a prompt with the wrong kind of reply must fail, not hang the caller.
    #[tokio::test]
    async fn wrong_kind_of_answer_is_refused() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let ask = prompts.ask_auth(&sink, auth_prompt());
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        let r = tokio::time::timeout(Duration::from_secs(2), async {
            (prompts.respond_choice(&id, "yes"), prompts.respond_host_key(&id, HostKeyDecision::Trust, None, true), prompts.respond_secret(&id, true))
        })
        .await;
        let (a, b, c) = r.expect("a wrong-kind answer must not deadlock");
        assert!(a.is_err() && b.is_err() && c.is_err());
        assert!(prompts.auth_prompt(&id).is_some(), "the prompt stays open for the right window");
        prompts.cancel_all(&sink);
        assert!(ask.await.is_none());
    }

    #[test]
    fn host_key_answers_are_checked() {
        let new = host_key_prompt("new");
        let new_type = host_key_prompt("newType");
        let changed = host_key_prompt("changed");
        use HostKeyDecision::*;
        // Reject is always fine.
        for p in [&new, &new_type, &changed] {
            assert!(check_host_key_answer(p, Reject, None, false).is_ok());
        }
        // A first connection is trusted like before.
        assert!(check_host_key_answer(&new, Trust, None, false).is_ok());
        assert!(check_host_key_answer(&new, Replace, Some("build.example.org"), true).is_err(), "nothing to replace");
        // A new key type needs the "I compared it" toggle.
        assert!(check_host_key_answer(&new_type, Trust, None, false).is_err());
        assert!(check_host_key_answer(&new_type, Trust, None, true).is_ok());
        assert!(check_host_key_answer(&new_type, Replace, Some("build.example.org"), true).is_err());
        // A changed key is never trusted, and replaced only with the typed host name.
        assert!(check_host_key_answer(&changed, Trust, None, true).is_err());
        assert!(check_host_key_answer(&changed, Replace, None, true).is_err());
        assert!(check_host_key_answer(&changed, Replace, Some(""), true).is_err());
        assert!(check_host_key_answer(&changed, Replace, Some("build.example"), true).is_err());
        assert!(check_host_key_answer(&changed, Replace, Some("  BUILD.example.ORG \n"), false).is_ok(), "trimmed, any case");
    }

    #[tokio::test]
    async fn a_refused_host_key_answer_keeps_the_prompt_open() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let ask = prompts.ask_host_key(&sink, host_key_prompt("changed"));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        assert!(matches!(prompts.view(&id), Some(PromptView::HostKey(_))), "the prompt window can read it");
        assert!(prompts.respond_host_key(&id, HostKeyDecision::Trust, None, true).is_err());
        assert!(prompts.respond_host_key(&id, HostKeyDecision::Replace, Some("other.host"), true).is_err());
        prompts.respond_host_key(&id, HostKeyDecision::Replace, Some("build.example.org"), false).unwrap();
        assert_eq!(ask.await, HostKeyDecision::Replace);
        assert!(prompts.respond_host_key(&id, HostKeyDecision::Reject, None, false).is_err(), "answered once");
    }

    #[tokio::test]
    async fn secure_choices_belong_to_the_prompt_window() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        // A secure choice: the main window can neither read nor answer it.
        let ask = prompts.ask_choice(&sink, choice_prompt(true));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        assert!(prompts.respond_choice_in(&id, "once", false).is_err());
        assert!(prompts.view(&id).is_some());
        prompts.respond_choice_in(&id, "once", true).unwrap();
        assert_eq!(ask.await, "once");

        // An ordinary one: only the main window answers, and an unknown answer is the default.
        let ask = prompts.ask_choice(&sink, choice_prompt(false));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        assert!(prompts.view(&id).is_none(), "no prompt window for ordinary choices");
        assert!(prompts.respond_choice_in(&id, "once", true).is_err());
        prompts.respond_choice_in(&id, "yes-please", false).unwrap();
        assert_eq!(ask.await, "deny");
    }

    #[tokio::test]
    async fn secrets_and_text_go_through_the_prompt_window() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let view = SecretView {
            title: "Recovery key".into(),
            message: "Write it down".into(),
            secret: Zeroizing::new("ABCD-EFGH".into()),
            qr_svg: None,
            ack_label: Some("I saved it".into()),
            tr: Texts::new(),
        };
        let ask = prompts.show_secret(&sink, view.clone());
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        assert_eq!(prompts.secret(&id).as_deref().map(String::as_str), Some("ABCD-EFGH"));
        // The main window's notice never carries the secret.
        let events = format!("{:?}", sink.0.lock().unwrap());
        assert!(!events.contains("ABCD"), "{events}");
        prompts.respond_secret(&id, true).unwrap();
        assert!(ask.await);
        // Dismissed or cancelled: false.
        let ask = prompts.show_secret(&sink, view);
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        prompts.cancel_all(&sink);
        assert!(!ask.await);

        let ask = prompts.ask_text(&sink, TextPrompt { title: "Join".into(), label: "Code".into(), ..Default::default() });
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        let id = open_id(&prompts).await;
        assert!(matches!(prompts.view(&id), Some(PromptView::Text(_))));
        prompts.respond_auth(&id, Some(AuthAnswer { answers: vec![Zeroizing::new("K7Q2".into())], remember: false })).unwrap();
        assert_eq!(ask.await.as_deref().map(String::as_str), Some("K7Q2"));
    }

    #[tokio::test]
    async fn a_prompt_can_end_with_a_reason() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let s = prompts.session(&sink);
        let vault = |kind: &str| VaultPrompt { prompt_id: String::new(), kind: kind.into(), title: "t".into(), message: String::new(), profile: None, error: None, tr: Texts::new() };
        // The window couldn't open.
        let ask = s.ask_vault(vault("unlock"));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        assert!(prompts.vault_prompt_open());
        prompts.end(s.id(), Ending::WindowFailed("no display".into()));
        assert!(ask.await.is_none());
        assert_eq!(s.ending(), Some(Ending::WindowFailed("no display".into())));
        assert_eq!(s.ending(), None, "read once");
        assert!(!prompts.vault_prompt_open());
        // "Forgot your password?" only ends an unlock question.
        let ask = s.ask_vault(vault("confirm"));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        assert!(prompts.forgot_password(s.id()).is_err());
        prompts.cancel(s.id());
        assert!(ask.await.is_none());
        assert_eq!(s.ending(), None, "simply closed");
        let ask = s.ask_vault(vault("unlock"));
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        prompts.forgot_password(s.id()).unwrap();
        assert!(ask.await.is_none());
        assert_eq!(s.ending(), Some(Ending::ForgotPassword));
    }

    /// A session keeps one prompt id (one window) across retries and closes it once.
    #[tokio::test]
    async fn a_session_asks_again_in_the_same_window() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let vault = |error: Option<&str>| VaultPrompt {
            prompt_id: String::new(),
            kind: "unlock".into(),
            title: "Unlock".into(),
            message: String::new(),
            profile: Some("Personal".into()),
            error: error.map(String::from),
            tr: Texts::new(),
        };
        let s = prompts.session(&sink);
        let id = s.id().to_string();
        for attempt in ["wrong", "right"] {
            let ask = s.ask_vault(vault((attempt == "right").then_some("Wrong master password")));
            tokio::pin!(ask);
            assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
            assert_eq!(open_id(&prompts).await, id, "the same prompt id every time");
            prompts.respond_auth(&id, Some(AuthAnswer { answers: vec![Zeroizing::new(attempt.into())], remember: false })).unwrap();
            assert_eq!(ask.await.unwrap().answers[0].as_str(), attempt);
        }
        assert_eq!(closed(&sink), 0, "the window stays open between questions");
        drop(s);
        assert_eq!(closed(&sink), 1);
        assert!(prompts.lock().is_empty());
    }
}
