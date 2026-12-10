//! The vault's own questions, asked in the secure prompt window: unlock, create the vault,
//! change the master password, recover with the recovery key, make or remove the recovery
//! key, and the step-up before risky actions (`confirm_master_password`: exporting a
//! private key, pairing a device).
//!
//! Nothing secret passes through the main window: the commands behind these take no
//! passwords and return none, and a recovery key is shown in the prompt window only. A
//! wrong answer is asked again in the window that is already open.
//!
//! The rules (at least 8 characters, both copies equal, the current password right) are
//! checked here; the window only helps the user get them right.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::prompts::{AuthAnswer, Ending, PromptSession, SecretView, VaultPrompt};
use crate::texts::{Said, Texts};
use crate::vault;

/// Right after creating the vault, setup shows the recovery key without asking again for
/// the password that was just typed twice: for this long, and only until the vault locks.
const SETUP_GRACE: Duration = Duration::from_secs(10 * 60);
const MIN_PASSWORD_CHARS: usize = 8;
fn wrong_password() -> Said {
    Said::new("core.vault.error.wrongPassword", &[], "Wrong master password. Try again.")
}

/// Kept in the core: which vault conversation is open, and the setup grace period.
#[derive(Default)]
pub struct FlowState {
    /// The prompt id of the vault conversation in progress. One at a time: starting
    /// another (Forgot password? while the unlock window is open) cancels it.
    current: Mutex<Option<String>>,
    /// Wakes the conversation waiting for an answer when another one takes over.
    taken_over: tokio::sync::Notify,
    /// When this unlock session created the vault.
    created_at: Mutex<Option<Instant>>,
    /// One new recovery key at a time (a double click, two windows): see
    /// `vault_recovery_create_prompt`.
    new_recovery_key: tokio::sync::Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FlowState {
    /// Ends the setup grace period (the vault locked, or the recovery key was saved).
    pub(crate) fn end_setup(&self) {
        *lock(&self.created_at) = None;
    }

    fn in_setup(&self) -> bool {
        lock(&self.created_at).is_some_and(|t| t.elapsed() < SETUP_GRACE)
    }

    /// The vault is open: any other unlock or recovery conversation is moot (one started
    /// again from the lock screen while the first was still checking a password).
    fn opened(&self) {
        *lock(&self.current) = None;
        self.taken_over.notify_waiters();
    }
}

/// One vault conversation: its prompt window, and (for the exclusive ones) the claim on
/// the "current conversation" slot, released when it ends however it ends.
struct Flow<'a> {
    state: &'a FlowState,
    session: PromptSession<'a>,
    exclusive: bool,
}

impl Drop for Flow<'_> {
    fn drop(&mut self) {
        if self.exclusive {
            let mut g = lock(&self.state.current);
            if g.as_deref() == Some(self.session.id()) {
                *g = None;
            }
        }
    }
}

impl Flow<'_> {
    /// Cancelled when a newer conversation took over.
    fn still_current(&self) -> Result<()> {
        if self.exclusive && lock(&self.state.current).as_deref() != Some(self.session.id()) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    /// The title's key is `core.vault.<kind>.title`.
    async fn ask(&self, kind: &str, title: &str, message: &Said, profile: &Option<String>, error: Option<Said>) -> Result<AuthAnswer> {
        let tr = Texts::new().with("title", &format!("core.vault.{kind}.title"), &[]).said("message", Some(message)).said("error", error.as_ref());
        let prompt = VaultPrompt { prompt_id: String::new(), kind: kind.into(), title: title.into(), message: message.text.clone(), profile: profile.clone(), error: error.map(|e| e.text), tr };
        let answer = self.until_taken_over(self.session.ask_vault(prompt)).await?;
        let answer = answer.ok_or_else(|| self.why_unanswered())?;
        // An answer that arrives after another conversation started doesn't count.
        self.still_current()?;
        Ok(answer)
    }

    /// Waits for `question`, unless another conversation takes over first: then the
    /// question is dropped (its window closes with the session) and this is Cancelled.
    async fn until_taken_over<T>(&self, question: impl std::future::Future<Output = T>) -> Result<T> {
        // Registered before the check, so a takeover between the two isn't missed.
        let taken_over = self.state.taken_over.notified();
        tokio::pin!(taken_over);
        taken_over.as_mut().enable();
        self.still_current()?;
        if !self.exclusive {
            return Ok(question.await);
        }
        tokio::select! {
            v = question => Ok(v),
            _ = &mut taken_over => Err(Error::Cancelled),
        }
    }

    /// Closed by the user, timed out or taken over: Cancelled. Otherwise the reason.
    fn why_unanswered(&self) -> Error {
        match self.session.ending() {
            Some(Ending::WindowFailed(why)) => Error::PromptWindow(why),
            Some(Ending::ForgotPassword) => Error::ForgotPassword,
            None => Error::Cancelled,
        }
    }
}

/// The answers of a vault prompt, missing ones empty.
fn fields<const N: usize>(answer: AuthAnswer) -> [Zeroizing<String>; N] {
    let mut it = answer.answers.into_iter();
    std::array::from_fn(|_| it.next().unwrap_or_else(|| Zeroizing::new(String::new())))
}

/// What is wrong with a new master password, if anything.
fn new_password_problem(new: &str, repeat: &str, current: Option<&str>) -> Option<Said> {
    if new.chars().count() < MIN_PASSWORD_CHARS {
        let min = MIN_PASSWORD_CHARS.to_string();
        return Some(Said::new("core.vault.error.tooShort", &[("min", &min)], format!("The master password needs at least {MIN_PASSWORD_CHARS} characters.")));
    }
    if new != repeat {
        return Some(Said::new("core.vault.error.mismatch", &[], "The two passwords don't match."));
    }
    if current == Some(new) {
        return Some(Said::new("core.vault.error.sameAsCurrent", &[], "The new password is the same as the current one."));
    }
    None
}

/// Argon2 and the vault file: off the async workers.
async fn on_blocking<T: Send + 'static>(core: &Arc<Core>, f: impl FnOnce(&Core) -> Result<T> + Send + 'static) -> Result<T> {
    let core = core.clone();
    tokio::task::spawn_blocking(move || f(&core)).await.map_err(|e| Error::Other(e.to_string()))?
}

impl Core {
    fn vault_flow_start(&self, exclusive: bool) -> Flow<'_> {
        let session = self.prompts.session(self.sink.as_ref());
        if exclusive {
            // The one waiting gives up and closes its window (see `Flow::ask`).
            *lock(&self.vault_flow.current) = Some(session.id().to_string());
            self.vault_flow.taken_over.notify_waiters();
        }
        Flow { state: &self.vault_flow, session, exclusive }
    }

    /// Unlocks the vault with the master password typed in the secure window. A wrong
    /// password is asked again in the same window. Cancelled when dismissed;
    /// `Error::ForgotPassword` when the user chose "Forgot your password?" there.
    pub async fn vault_unlock_prompt(self: &Arc<Self>, profile: Option<String>) -> Result<()> {
        if self.is_unlocked() {
            return Ok(());
        }
        if !vault::exists(&self.paths.vault()) {
            return Err(Error::NoVault);
        }
        let flow = self.vault_flow_start(true);
        let mut error = None;
        let result = loop {
            let message = Said::new("core.vault.unlock.message", &[], "Enter your master password to open the vault.");
            let answer = match flow.ask("unlock", "Unlock Watermelon", &message, &profile, error.take()).await {
                Ok(a) => a,
                Err(e) => break Err(e),
            };
            let [password] = fields(answer);
            if password.is_empty() {
                error = Some(Said::new("core.vault.error.enterPassword", &[], "Enter your master password."));
                continue;
            }
            match on_blocking(self, move |c| c.vault_unlock(&password)).await {
                Ok(()) => break Ok(()),
                Err(Error::WrongPassword) => error = Some(wrong_password()),
                Err(e) => break Err(e),
            }
        };
        match result {
            Ok(()) => {
                self.vault_flow.opened();
                Ok(())
            }
            // Ended because another conversation opened the vault: that's a success here.
            Err(Error::Cancelled) if self.is_unlocked() => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Creates the vault with a new master password typed twice in the secure window.
    pub async fn vault_create_prompt(self: &Arc<Self>, profile: Option<String>) -> Result<()> {
        if vault::exists(&self.paths.vault()) {
            return Err(Error::VaultExists);
        }
        let flow = self.vault_flow_start(true);
        let mut error = None;
        loop {
            let message = Said::new("core.vault.create.message", &[], "It encrypts your vault on this computer. Nobody can reset it for you, so pick one you will remember.");
            let [password, repeat] = fields(flow.ask("create", "Create your master password", &message, &profile, error.take()).await?);
            if let Some(problem) = new_password_problem(&password, &repeat, None) {
                error = Some(problem);
                continue;
            }
            match on_blocking(self, move |c| c.vault_create(&password)).await {
                Ok(()) => {
                    *lock(&self.vault_flow.created_at) = Some(Instant::now());
                    return Ok(());
                }
                Err(Error::Invalid(m)) => error = Some(Said::plain(m)),
                Err(e) => return Err(e),
            }
        }
    }

    /// Current password, then the new one twice, in the secure window.
    pub async fn vault_change_password_prompt(self: &Arc<Self>) -> Result<()> {
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        let flow = self.vault_flow_start(true);
        let mut error = None;
        loop {
            let message = Said::new("core.vault.change.message", &[], "From now on the vault opens with the new password. If you forget it, only a recovery key gets you back in.");
            let [current, new, repeat] = fields(flow.ask("change", "Change the master password", &message, &None, error.take()).await?);
            if current.is_empty() {
                error = Some(Said::new("core.vault.error.enterCurrent", &[], "Enter your current master password."));
                continue;
            }
            if let Some(problem) = new_password_problem(&new, &repeat, Some(&current)) {
                error = Some(problem);
                continue;
            }
            match on_blocking(self, move |c| c.vault_change_password(&current, &new)).await {
                Ok(()) => return Ok(()),
                Err(Error::WrongPassword) => error = Some(Said::new("core.vault.error.currentWrong", &[], "The current password is wrong.")),
                Err(Error::Invalid(m)) => error = Some(Said::plain(m)),
                Err(e) => return Err(e),
            }
        }
    }

    /// Forgot the password: the recovery key and a new password (twice) in the secure
    /// window open the vault and set the new password.
    pub async fn vault_recover_prompt(self: &Arc<Self>, profile: Option<String>) -> Result<()> {
        if self.is_unlocked() {
            return Err(Error::Invalid("Watermelon is already unlocked".into()));
        }
        if !vault::exists(&self.paths.vault()) {
            return Err(Error::NoVault);
        }
        if self.app_state().recovery_key_created_at.is_none() {
            return Err(Error::Invalid("This vault has no recovery key".into()));
        }
        let flow = self.vault_flow_start(true);
        let mut error = None;
        loop {
            let message = Said::new("core.vault.recover.message", &[], "Type the recovery key you saved, then choose a new master password.");
            let [key, new, repeat] = fields(flow.ask("recover", "Use your recovery key", &message, &profile, error.take()).await?);
            if key.trim().is_empty() {
                error = Some(Said::new("core.vault.error.enterRecoveryKey", &[], "Type your recovery key."));
                continue;
            }
            if let Some(problem) = new_password_problem(&new, &repeat, None) {
                error = Some(problem);
                continue;
            }
            match on_blocking(self, move |c| c.vault_recover(&key, &new)).await {
                Ok(()) => {
                    self.vault_flow.opened();
                    return Ok(());
                }
                Err(Error::Invalid(m)) => error = Some(Said::plain(m)),
                Err(Error::WrongPassword) => error = Some(Said::new("core.vault.error.recoveryKeyWrong", &[], "That recovery key doesn't open this vault.")),
                Err(e) => return Err(e),
            }
        }
    }

    /// Makes (or replaces) the recovery key and shows it once in the secure window, with
    /// a Copy button and an "I saved it" box. Asks for the master password first, except
    /// during setup right after the vault was created. Returns whether the user confirmed
    /// that they saved it.
    ///
    /// Two steps: the new key takes effect only once the user confirms. Closed, timed out
    /// or cancelled before that, nothing changes and the current key (if any) still works.
    pub async fn vault_recovery_create_prompt(self: &Arc<Self>) -> Result<bool> {
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        let flow = self.vault_flow_start(true);
        // One new key at a time. A second request (a double click, Settings while setup's
        // window is open) has just taken over: the first one's window closes, its key never
        // takes effect, and this waits for it to finish.
        let _one = self.vault_flow.new_recovery_key.lock().await;
        flow.still_current()?;
        if !self.vault_flow.in_setup() {
            let reason = if self.app_state().recovery_key_created_at.is_some() {
                Said::new("core.vault.reason.newRecoveryKey", &[], "Make a new recovery key. The current one stops working.")
            } else {
                Said::new("core.vault.reason.firstRecoveryKey", &[], "Make a recovery key for this vault.")
            };
            self.confirm_in(&flow, &reason).await?;
        }
        flow.still_current()?;
        let prepared = on_blocking(self, |c| c.vault_recovery_prepare()).await?;
        // Taken over while on screen (a newer key was asked for): this key closes unused.
        let saved = flow
            .until_taken_over(flow.session.show_secret(SecretView {
                title: "Your recovery key".into(),
                message: "If you forget the master password, this key opens the vault and lets you set a new one. It is shown only now, and anyone who has it can open the vault: keep it in a password manager or on paper, away from this computer. It takes effect when you press Done.".into(),
                secret: prepared.display(),
                qr_svg: None,
                ack_label: Some("I saved my recovery key somewhere safe".into()),
                tr: Texts::new().with("title", "core.vault.recoveryKey.title", &[]).with("message", "core.vault.recoveryKey.message", &[]).with("ack", "core.vault.recoveryKey.ack", &[]),
            }))
            .await?;
        if !saved {
            return match flow.session.ending() {
                Some(Ending::WindowFailed(why)) => Err(Error::PromptWindow(why)),
                _ => Ok(false),
            };
        }
        on_blocking(self, move |c| c.vault_recovery_commit(prepared)).await?;
        self.vault_flow.end_setup();
        Ok(true)
    }

    /// Removes the recovery key after the master password.
    pub async fn vault_recovery_remove_prompt(self: &Arc<Self>) -> Result<()> {
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        let flow = self.vault_flow_start(true);
        self.confirm_in(&flow, &Said::new("core.vault.reason.removeRecoveryKey", &[], "Remove the recovery key. Afterwards only the master password opens this vault.")).await?;
        on_blocking(self, |c| c.vault_recovery_drop()).await
    }

    /// Step-up before a risky action: asks for the current master password in the secure
    /// window and checks it against the vault. A wrong password is asked again in the same
    /// window; `Error::Cancelled` when dismissed. `reason` says what it is for, in the
    /// user's terms ("Export the private key “deploy”.").
    pub async fn confirm_master_password(self: &Arc<Self>, reason: Said) -> Result<()> {
        let flow = self.vault_flow_start(false);
        self.confirm_in(&flow, &reason).await
    }

    async fn confirm_in(self: &Arc<Self>, flow: &Flow<'_>, reason: &Said) -> Result<()> {
        if !self.is_unlocked() {
            return Err(Error::Locked);
        }
        let mut error = None;
        loop {
            let [password] = fields(flow.ask("confirm", "Confirm with your master password", reason, &None, error.take()).await?);
            if password.is_empty() {
                error = Some(Said::new("core.vault.error.enterPassword", &[], "Enter your master password."));
                continue;
            }
            match on_blocking(self, move |c| c.vault_check_password(&password)).await {
                Ok(()) => return Ok(()),
                Err(Error::WrongPassword) => error = Some(wrong_password()),
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{OnceLock, Weak};

    use super::*;
    use crate::events::{Event, EventSink};
    use crate::paths::Paths;
    use crate::prompts::PromptView;

    /// What the scripted user does at the next prompt.
    enum Step {
        Type(Vec<String>),
        Ack(bool),
        Cancel,
        /// "Forgot your password?" in the window
        Forgot,
        /// The window couldn't be opened.
        NoWindow,
    }

    /// Answers secure-window prompts from a script, like a user would, and records what
    /// was asked (kind, error shown, prompt id).
    #[derive(Default)]
    struct ScriptedUser {
        core: OnceLock<Weak<Core>>,
        script: Mutex<VecDeque<Step>>,
        asked: Mutex<Vec<(String, Option<String>, String)>>,
        secrets: Mutex<Vec<String>>,
    }

    impl EventSink for ScriptedUser {
        fn emit(&self, e: Event) {
            let Event::SecurePrompt(n) = e else { return };
            let Some(core) = self.core.get().and_then(Weak::upgrade) else { return };
            let error = match core.prompts.view(&n.prompt_id) {
                Some(PromptView::Vault(v)) => v.error,
                Some(PromptView::Secret(s)) => {
                    self.secrets.lock().unwrap().push(s.secret.to_string());
                    None
                }
                _ => None,
            };
            self.asked.lock().unwrap().push((n.kind.clone(), error, n.prompt_id.clone()));
            let step = self.script.lock().unwrap().pop_front();
            match step {
                Some(Step::Type(values)) => {
                    let answers = values.into_iter().map(Zeroizing::new).collect();
                    core.prompts.respond_auth(&n.prompt_id, Some(AuthAnswer { answers, remember: false })).unwrap();
                }
                Some(Step::Ack(ok)) => core.prompts.respond_secret(&n.prompt_id, ok).unwrap(),
                Some(Step::Forgot) => core.prompts.forgot_password(&n.prompt_id).unwrap(),
                Some(Step::NoWindow) => core.prompts.end(&n.prompt_id, crate::prompts::Ending::WindowFailed("no display".into())),
                Some(Step::Cancel) | None => core.prompts.cancel(&n.prompt_id),
            }
        }
    }

    fn setup() -> (tempfile::TempDir, Arc<Core>, Arc<ScriptedUser>) {
        let dir = tempfile::tempdir().unwrap();
        let user = Arc::new(ScriptedUser::default());
        let core = Core::new(Paths::at(dir.path()), user.clone()).unwrap();
        user.core.set(Arc::downgrade(&core)).unwrap();
        (dir, core, user)
    }

    fn play(user: &ScriptedUser, steps: impl IntoIterator<Item = Step>) {
        let mut s = user.script.lock().unwrap();
        s.clear();
        s.extend(steps);
        user.asked.lock().unwrap().clear();
    }

    fn asked(user: &ScriptedUser) -> Vec<(String, Option<String>)> {
        user.asked.lock().unwrap().iter().map(|(k, e, _)| (k.clone(), e.clone())).collect()
    }

    fn one_window(user: &ScriptedUser) -> bool {
        let a = user.asked.lock().unwrap();
        a.windows(2).all(|w| w[0].2 == w[1].2)
    }

    const PW: &str = "correct horse battery";

    /// The user types these values into the prompt's fields.
    fn ty(values: &[&str]) -> Step {
        Step::Type(values.iter().map(|v| v.to_string()).collect())
    }

    #[tokio::test]
    async fn unlock_retries_in_the_same_window() {
        let (_dir, core, user) = setup();
        core.vault_create_fast_for_tests(PW).unwrap();
        core.vault_lock();

        play(&user, [ty(&["nope"]), ty(&[""]), ty(&[PW])]);
        core.vault_unlock_prompt(Some("Personal".into())).await.unwrap();
        assert!(core.is_unlocked());
        let a = asked(&user);
        assert_eq!(a.len(), 3);
        assert!(a.iter().all(|(k, _)| k == "unlock"));
        assert_eq!(a[0].1, None);
        assert_eq!(a[1].1, Some(wrong_password().text));
        assert!(a[2].1.is_some(), "an empty answer is refused too");
        assert!(one_window(&user), "every retry reuses the prompt id (the open window)");

        core.vault_lock();
        play(&user, [ty(&["nope"]), Step::Cancel]);
        assert!(matches!(core.vault_unlock_prompt(None).await, Err(Error::Cancelled)));
        assert!(!core.is_unlocked());

        // "Forgot your password?" and a window that can't open end it with their own kinds.
        play(&user, [ty(&["nope"]), Step::Forgot]);
        assert!(matches!(core.vault_unlock_prompt(None).await, Err(Error::ForgotPassword)));
        play(&user, [Step::NoWindow]);
        assert!(matches!(core.vault_unlock_prompt(None).await, Err(Error::PromptWindow(m)) if m == "no display"));
        // A vault question holds off auto-lock (checked in Core::check_auto_lock).
        assert!(!core.prompts.vault_prompt_open());
    }

    #[tokio::test]
    async fn step_up_checks_the_master_password() {
        let (_dir, core, user) = setup();
        core.vault_create_fast_for_tests(PW).unwrap();
        play(&user, [ty(&["guess"]), ty(&[PW])]);
        core.confirm_master_password(Said::plain("Export the private key “deploy”.")).await.unwrap();
        assert_eq!(asked(&user), vec![("confirm".into(), None), ("confirm".into(), Some(wrong_password().text))]);
        play(&user, [Step::Cancel]);
        assert!(matches!(core.confirm_master_password(Said::plain("x")).await, Err(Error::Cancelled)));
        core.vault_lock();
        assert!(matches!(core.confirm_master_password(Said::plain("x")).await, Err(Error::Locked)));
    }

    #[tokio::test]
    async fn create_then_recovery_key_in_setup() {
        let (dir, core, user) = setup();
        play(&user, [ty(&["short", "short"]), ty(&[PW, "something else"]), ty(&[PW, PW])]);
        core.vault_create_prompt(None).await.unwrap();
        assert!(core.is_unlocked());
        let errors: Vec<_> = asked(&user).into_iter().map(|(_, e)| e).collect();
        assert!(errors[1].as_deref().is_some_and(|e| e.contains("8 characters")), "{errors:?}");
        assert!(errors[2].as_deref().is_some_and(|e| e.contains("match")), "{errors:?}");
        assert!(matches!(core.vault_create_prompt(None).await, Err(Error::VaultExists)));

        // Setup: the key is shown right away, without the password again.
        play(&user, [Step::Ack(true)]);
        assert!(core.vault_recovery_create_prompt().await.unwrap());
        assert_eq!(asked(&user), vec![("secret".into(), None)]);
        let key = user.secrets.lock().unwrap().last().cloned().unwrap();
        assert!(vault::unlock_with_recovery(&Paths::at(dir.path()).vault(), &key).is_ok());

        // Once saved, a new key needs the password. A dismissed key reports false and
        // changes nothing: the saved key still opens the vault, the dismissed one doesn't.
        play(&user, [ty(&[PW]), Step::Ack(false)]);
        assert!(!core.vault_recovery_create_prompt().await.unwrap());
        assert_eq!(asked(&user).iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["confirm", "secret"]);
        assert!(one_window(&user), "password, then the key, in one window");
        let dismissed = user.secrets.lock().unwrap().last().cloned().unwrap();
        assert_ne!(dismissed, key);
        assert!(vault::unlock_with_recovery(&Paths::at(dir.path()).vault(), &key).is_ok());
        assert!(vault::unlock_with_recovery(&Paths::at(dir.path()).vault(), &dismissed).is_err());

        play(&user, [ty(&[PW])]);
        core.vault_recovery_remove_prompt().await.unwrap();
        assert!(core.app_state().recovery_key_created_at.is_none());
    }

    #[tokio::test]
    async fn setup_grace_ends_when_the_vault_locks() {
        let (_dir, core, user) = setup();
        play(&user, [ty(&[PW, PW])]);
        core.vault_create_prompt(None).await.unwrap();
        core.vault_lock();
        play(&user, [ty(&[PW])]);
        core.vault_unlock_prompt(None).await.unwrap();
        play(&user, [Step::Cancel]);
        assert!(matches!(core.vault_recovery_create_prompt().await, Err(Error::Cancelled)));
        assert_eq!(asked(&user), vec![("confirm".into(), None)], "the password is asked again");
    }

    #[tokio::test]
    async fn change_password_and_recover() {
        let (_dir, core, user) = setup();
        core.vault_create_fast_for_tests(PW).unwrap();
        let new_pw = "new master password";
        play(&user, [ty(&["wrong current", new_pw, new_pw]), ty(&[PW, PW, PW]), ty(&[PW, new_pw, new_pw])]);
        core.vault_change_password_prompt().await.unwrap();
        let errors: Vec<_> = asked(&user).into_iter().map(|(_, e)| e).collect();
        assert_eq!(errors[1].as_deref(), Some("The current password is wrong."));
        assert!(errors[2].as_deref().is_some_and(|e| e.contains("same")), "{errors:?}");

        // No recovery key: recovering is refused before any window opens.
        core.vault_lock();
        play(&user, []);
        assert!(matches!(core.vault_recover_prompt(None).await, Err(Error::Invalid(_))));
        assert!(asked(&user).is_empty());

        play(&user, [ty(&[new_pw]), ty(&[new_pw]), Step::Ack(true)]);
        core.vault_unlock_prompt(None).await.unwrap();
        assert!(core.vault_recovery_create_prompt().await.unwrap());
        let key = user.secrets.lock().unwrap().last().cloned().unwrap();
        core.vault_lock();

        let final_pw = "recovered password";
        let sloppy = key.to_lowercase().replace('-', " ");
        play(&user, [ty(&["0000-0000-0000-0000-0000-0000-0000-0000", final_pw, final_pw]), ty(&[&sloppy, final_pw, final_pw])]);
        core.vault_recover_prompt(None).await.unwrap();
        assert!(core.is_unlocked());
        assert!(asked(&user)[1].1.is_some(), "a wrong key is asked again with an error");
        core.vault_lock();
        assert!(matches!(core.vault_unlock(new_pw), Err(Error::WrongPassword)));
        core.vault_unlock(final_pw).unwrap();
    }

    /// "Forgot password?" while the unlock window is open: the unlock is cancelled and
    /// only the recovery window remains.
    #[tokio::test]
    async fn a_new_vault_conversation_cancels_the_open_one() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(Paths::at(dir.path()), Arc::new(crate::events::NullSink)).unwrap();
        core.vault_create_fast_for_tests(PW).unwrap();
        core.vault_lock();
        let c = core.clone();
        let unlock = tokio::spawn(async move { c.vault_unlock_prompt(None).await });
        for _ in 0..200 {
            if lock(&core.vault_flow.current).is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let second = core.vault_flow_start(true);
        assert!(matches!(unlock.await.unwrap(), Err(Error::Cancelled)));
        assert!(second.still_current().is_ok());
        drop(second);
        assert!(lock(&core.vault_flow.current).is_none());
    }

    /// Two requests for a new recovery key at once (a double click in setup): the first
    /// one's window closes unused, only the second is shown and committed.
    #[tokio::test]
    async fn a_second_recovery_key_request_takes_over() {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(crate::events::VecSink::default());
        let core = Core::new(Paths::at(dir.path()), sink.clone()).unwrap();
        core.vault_create_fast_for_tests(PW).unwrap();
        *lock(&core.vault_flow.created_at) = Some(Instant::now()); // setup: no password asked
        let shown = || {
            sink.0.lock().unwrap().iter().filter_map(|e| match e {
                Event::SecurePrompt(n) if n.kind == "secret" => Some(n.prompt_id.clone()),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let c = core.clone();
        let first = tokio::spawn(async move { c.vault_recovery_create_prompt().await });
        while shown().is_empty() {
            tokio::task::yield_now().await;
        }
        let c = core.clone();
        let second = tokio::spawn(async move { c.vault_recovery_create_prompt().await });
        assert!(matches!(first.await.unwrap(), Err(Error::Cancelled)));
        while shown().len() < 2 {
            tokio::task::yield_now().await;
        }
        let ids = shown();
        assert!(!core.prompts.is_open(&ids[0]), "the first key's window is gone");
        core.prompts.respond_secret(&ids[1], true).unwrap();
        assert!(second.await.unwrap().unwrap());
        assert!(core.app_state().recovery_key_created_at.is_some());
    }

    #[test]
    fn new_password_rules() {
        assert!(new_password_problem("1234567", "1234567", None).is_some());
        assert!(new_password_problem("12345678", "12345679", None).is_some());
        assert!(new_password_problem("12345678", "12345678", Some("12345678")).is_some());
        assert!(new_password_problem("ünïcødé!", "ünïcødé!", None).is_none(), "characters, not bytes");
    }
}
