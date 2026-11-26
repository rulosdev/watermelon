//! Questions the core has to ask a human: "trust this host key?", "password?".
//!
//! The core emits a prompt event and waits on a oneshot channel. Secret answers are
//! collected by the app layer in a dedicated minimal window, never by the main UI.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::events::{Event, EventSink};
use crate::model::new_id;

const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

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
    /// Replace a changed key (the UI made the user type the host name first).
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
    /// Returned when the prompt times out or is dismissed.
    pub default_choice: String,
}

pub struct AuthAnswer {
    pub answers: Vec<Zeroizing<String>>,
    pub remember: bool,
}

enum Pending {
    HostKey(oneshot::Sender<HostKeyDecision>),
    Auth(oneshot::Sender<Option<AuthAnswer>>, Box<AuthPrompt>),
    Choice(oneshot::Sender<String>),
}

#[derive(Default)]
pub struct Prompts {
    pending: Mutex<HashMap<String, Pending>>,
}

/// Removes a pending prompt and tells the UI it is gone, however the wait ends: answered,
/// timed out, or the waiting future dropped (an authentication timeout, a closed
/// connection).
struct PendingGuard<'a> {
    prompts: &'a Prompts,
    sink: &'a dyn EventSink,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.prompts.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.id);
        self.sink.emit(Event::PromptClosed { prompt_id: std::mem::take(&mut self.id) });
    }
}

impl Prompts {
    pub async fn ask_host_key(&self, sink: &dyn EventSink, mut prompt: HostKeyPrompt) -> HostKeyDecision {
        let (tx, rx) = oneshot::channel();
        prompt.prompt_id = new_id();
        let id = prompt.prompt_id.clone();
        self.pending.lock().unwrap().insert(id.clone(), Pending::HostKey(tx));
        let _guard = PendingGuard { prompts: self, sink, id };
        sink.emit(Event::HostKeyPrompt(prompt));
        tokio::time::timeout(PROMPT_TIMEOUT, rx).await.ok().and_then(|r| r.ok()).unwrap_or(HostKeyDecision::Reject)
    }

    pub async fn ask_auth(&self, sink: &dyn EventSink, mut prompt: AuthPrompt) -> Option<AuthAnswer> {
        let (tx, rx) = oneshot::channel();
        prompt.prompt_id = new_id();
        let id = prompt.prompt_id.clone();
        self.pending.lock().unwrap().insert(id.clone(), Pending::Auth(tx, Box::new(prompt.clone())));
        let _guard = PendingGuard { prompts: self, sink, id };
        sink.emit(Event::AuthPrompt(prompt));
        tokio::time::timeout(PROMPT_TIMEOUT, rx).await.ok().and_then(|r| r.ok()).flatten()
    }

    pub async fn ask_choice(&self, sink: &dyn EventSink, mut prompt: ChoicePrompt) -> String {
        let (tx, rx) = oneshot::channel();
        prompt.prompt_id = new_id();
        let id = prompt.prompt_id.clone();
        let default = prompt.default_choice.clone();
        self.pending.lock().unwrap().insert(id.clone(), Pending::Choice(tx));
        let _guard = PendingGuard { prompts: self, sink, id };
        sink.emit(Event::ChoicePrompt(prompt));
        tokio::time::timeout(PROMPT_TIMEOUT, rx).await.ok().and_then(|r| r.ok()).unwrap_or(default)
    }

    pub fn respond_choice(&self, prompt_id: &str, choice: &str) -> Result<()> {
        match self.pending.lock().unwrap().remove(prompt_id) {
            Some(Pending::Choice(tx)) => {
                let _ = tx.send(choice.to_string());
                Ok(())
            }
            Some(other) => {
                self.pending.lock().unwrap().insert(prompt_id.to_string(), other);
                Err(Error::Invalid("not a choice prompt".into()))
            }
            None => Err(Error::NotFound("prompt".into())),
        }
    }

    pub fn respond_host_key(&self, prompt_id: &str, decision: HostKeyDecision) -> Result<()> {
        match self.pending.lock().unwrap().remove(prompt_id) {
            Some(Pending::HostKey(tx)) => {
                let _ = tx.send(decision);
                Ok(())
            }
            Some(other) => {
                self.pending.lock().unwrap().insert(prompt_id.to_string(), other);
                Err(Error::Invalid("not a host key prompt".into()))
            }
            None => Err(Error::NotFound("prompt".into())),
        }
    }

    pub fn respond_auth(&self, prompt_id: &str, answer: Option<AuthAnswer>) -> Result<()> {
        match self.pending.lock().unwrap().remove(prompt_id) {
            Some(Pending::Auth(tx, _)) => {
                let _ = tx.send(answer);
                Ok(())
            }
            Some(other) => {
                self.pending.lock().unwrap().insert(prompt_id.to_string(), other);
                Err(Error::Invalid("not an authentication prompt".into()))
            }
            None => Err(Error::NotFound("prompt".into())),
        }
    }

    pub fn auth_prompt(&self, prompt_id: &str) -> Option<AuthPrompt> {
        match self.pending.lock().unwrap().get(prompt_id) {
            Some(Pending::Auth(_, p)) => Some((**p).clone()),
            _ => None,
        }
    }

    /// Answers every open prompt with "no" (used when the vault locks) and closes them in
    /// the UI.
    pub fn cancel_all(&self, sink: &dyn EventSink) {
        let drained: Vec<(String, Pending)> = self.pending.lock().unwrap().drain().collect();
        for (id, p) in drained {
            match p {
                Pending::HostKey(tx) => {
                    let _ = tx.send(HostKeyDecision::Reject);
                }
                Pending::Auth(tx, _) => {
                    let _ = tx.send(None);
                }
                Pending::Choice(tx) => {
                    let _ = tx.send(String::new());
                }
            }
            sink.emit(Event::PromptClosed { prompt_id: id });
        }
    }
}

/// Yes/no confirmation. Defaults to "no" when dismissed or timed out.
pub async fn confirm(core: &crate::core::Core, title: &str, message: &str, action: &str) -> bool {
    let prompt = ChoicePrompt {
        prompt_id: String::new(),
        title: title.into(),
        message: message.into(),
        choices: vec![
            Choice { id: "no".into(), label: "Cancel".into(), primary: false, danger: false },
            Choice { id: "yes".into(), label: action.into(), primary: true, danger: false },
        ],
        default_choice: "no".into(),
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

    #[tokio::test]
    async fn abandoned_prompts_are_closed() {
        let prompts = Prompts::default();
        let sink = VecSink::default();
        let prompt = AuthPrompt {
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
        };
        // The waiting side gives up (an authentication timeout drops the future).
        let r = tokio::time::timeout(Duration::from_millis(20), prompts.ask_auth(&sink, prompt.clone())).await;
        assert!(r.is_err());
        assert!(prompts.pending.lock().unwrap().is_empty());
        assert_eq!(closed(&sink), 1);
        // Locking answers and closes the open ones.
        let ask = prompts.ask_auth(&sink, prompt);
        tokio::pin!(ask);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut ask).await.is_err());
        prompts.cancel_all(&sink);
        assert!(ask.await.is_none());
        assert!(closed(&sink) >= 2);
    }
}
