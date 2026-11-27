//! Debug builds only (not compiled into release): with `WATERMELON_SMOKE=1` the smoke test
//! (src/lib/smoke.ts) drives the real app from the main window. It can't type into the
//! secure prompt windows, so in that mode prompts are answered here instead of opening a
//! window:
//! - vault prompts: answers queued with `dev_smoke(answers)` (an empty list closes the
//!   window), otherwise the smoke master password (`WATERMELON_SMOKE_PASSWORD`, by default
//!   "smoke master password"); if that default is refused too, the prompt is cancelled,
//!   so a script mistake can't loop;
//! - secrets: remembered (a queued `{recovery}` answer types the last one) and acknowledged;
//! - host keys: new keys and new key types are trusted, changed keys rejected;
//! - secure choices: their default; passwords and text entries: queued answers or cancel.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use tauri::{AppHandle, Manager};
use wm_core::prompts::{AuthAnswer, HostKeyDecision, PromptView};
use zeroize::Zeroizing;

use crate::commands::App;

struct Script {
    queue: VecDeque<Vec<String>>,
    last_secret: Option<Zeroizing<String>>,
    /// Prompt ids already answered with the default password: refused again, they are
    /// cancelled instead of looping.
    defaulted: Vec<String>,
}

static SCRIPT: Mutex<Script> = Mutex::new(Script { queue: VecDeque::new(), last_secret: None, defaulted: Vec::new() });

pub fn enabled() -> bool {
    std::env::var("WATERMELON_SMOKE").as_deref() == Ok("1")
}

fn password() -> String {
    std::env::var("WATERMELON_SMOKE_PASSWORD").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "smoke master password".into())
}

/// The `dev_smoke` command: prints `line`, queues `answers` for the next vault, password
/// or text prompt, and returns the smoke test's settings.
pub fn command(line: Option<String>, answers: Option<Vec<String>>) -> Option<BTreeMap<String, String>> {
    if !enabled() {
        return None;
    }
    if let Some(l) = line {
        eprintln!("[smoke] {l}");
    }
    if let Some(a) = answers {
        SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).queue.push_back(a);
    }
    let mut cfg = BTreeMap::new();
    for (k, env) in [("key", "WATERMELON_SMOKE_KEY"), ("port", "WATERMELON_SMOKE_PORT"), ("user", "USER")] {
        cfg.insert(k.to_string(), std::env::var(env).unwrap_or_default());
    }
    cfg.insert("password".into(), password());
    Some(cfg)
}

/// Answers a prompt-window prompt in smoke mode. True when it was taken care of (no
/// window).
pub fn answer(app: &AppHandle, id: &str) -> bool {
    if !enabled() {
        return false;
    }
    let id = id.to_string();
    let app = app.clone();
    // Answered from a task: the core is still inside `emit`.
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<App>() else { return };
        let prompts = &state.core.prompts;
        let Some(view) = prompts.view(&id) else { return };
        let fields = |values: Vec<String>| {
            let last = SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).last_secret.clone();
            let answers = values
                .into_iter()
                .map(|v| match (v.as_str(), &last) {
                    ("{recovery}", Some(k)) => k.clone(),
                    // typed carelessly: lower case, spaces for dashes
                    ("{recovery-sloppy}", Some(k)) => Zeroizing::new(k.to_lowercase().replace('-', " ")),
                    _ => Zeroizing::new(v),
                })
                .collect();
            Some(AuthAnswer { answers, remember: false })
        };
        let queued = || SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).queue.pop_front();
        let result = match view {
            PromptView::HostKey(p) => {
                let decision = if p.kind == "changed" { HostKeyDecision::Reject } else { HostKeyDecision::Trust };
                prompts.respond_host_key(&id, decision, None, true)
            }
            PromptView::Choice(p) => prompts.respond_choice_in(&id, &p.default_choice, true),
            PromptView::Secret(s) => {
                SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).last_secret = Some(s.secret.clone());
                prompts.respond_secret(&id, true)
            }
            PromptView::Vault(v) => {
                let pw = password();
                // A queued (wrong) answer is usually followed by the right one: the default.
                // Only a refused default ends the prompt, so a script mistake can't loop.
                let refused_default = v.error.is_some() && SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).defaulted.contains(&id);
                let answer = match queued() {
                    // an empty answer closes the window
                    Some(values) if values.is_empty() => None,
                    Some(values) => fields(values),
                    None if refused_default => None,
                    None => {
                        SCRIPT.lock().unwrap_or_else(PoisonError::into_inner).defaulted.push(id.clone());
                        match v.kind.as_str() {
                            "unlock" | "confirm" => fields(vec![pw]),
                            "create" => fields(vec![pw.clone(), pw]),
                            _ => None,
                        }
                    }
                };
                prompts.respond_auth(&id, answer)
            }
            PromptView::Auth(_) | PromptView::Text(_) => prompts.respond_auth(&id, queued().filter(|v| !v.is_empty()).and_then(fields)),
        };
        if let Err(e) = result {
            eprintln!("[smoke] could not answer prompt {id}: {e}");
        }
    });
    true
}

/// The smoke test ends by switching profiles, which restarts the app. A normal restart
/// starts a new process and exits; under `tauri dev` that ends the dev command and its
/// dev server, and the new process has no UI to run the second pass. In smoke mode the
/// process image is replaced instead (same pid, so `tauri dev` keeps going). Descriptors
/// are close-on-exec, so the profile lock and the single-instance name are released.
pub fn restart_in_place() {
    #[cfg(unix)]
    if enabled() {
        use std::os::unix::process::CommandExt;
        if let Ok(exe) = std::env::current_exe() {
            let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
            eprintln!("[smoke] could not restart in place: {err}");
        }
    }
}
