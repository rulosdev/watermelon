//! Watermelon core: everything that is not UI. No Tauri dependency, so it can be
//! shared with mobile builds and a future CLI.

pub(crate) mod agentfwd;
pub mod agents;
pub mod core;
pub mod crypto;
pub mod error;
pub mod events;
pub mod import;
pub mod keys;
pub mod model;
pub mod openwith;
pub mod ops;
pub mod paths;
pub mod profiles;
pub mod prompts;
pub mod sanitize;
pub mod sftp;
pub mod ssh;
pub mod sshconfig;
pub mod stats;
pub mod sync;
pub(crate) mod sysagent;
pub mod terminal;
pub mod termlog;
pub mod texts;
pub mod transfers;
pub mod tunnels;
pub mod validate;
pub mod vault;
pub mod vault_flows;
#[cfg(windows)]
pub(crate) mod win;

pub use crate::core::Core;
pub use error::{Error, Result};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
