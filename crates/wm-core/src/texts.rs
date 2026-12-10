//! Keys for the text the core writes for people (prompt titles and messages, notices).
//!
//! The core keeps writing its English text, and next to it names each piece by a key in
//! the UI's translation files (`core.*` in `src/locales/<lang>/core.json`) with the values
//! to fill in. The UI shows the piece in its language when it has that key, and the
//! English text when it doesn't (a newer core, a key not translated yet). Text that comes
//! from a server, a file or the user is never keyed: it is shown as it is.

use std::collections::BTreeMap;

use serde::Serialize;

/// One piece of text: a translation key and the values of its `{params}`.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Tr {
    pub key: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, String>,
}

/// A key with its params, e.g. `tr("prompt.sudo.title", &[("host", &label)])`.
pub fn tr(key: &str, args: &[(&str, &str)]) -> Tr {
    Tr { key: key.into(), args: args.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect() }
}

/// English text and the key the UI translates it by (`None`: shown as it is, e.g. a
/// message that came from somewhere else).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub text: String,
    pub tr: Option<Tr>,
}

impl Said {
    pub fn new(key: &str, args: &[(&str, &str)], text: impl Into<String>) -> Said {
        Said { text: text.into(), tr: Some(tr(key, args)) }
    }

    /// Text with no key (from a server, the system, or an error of the core's own).
    pub fn plain(text: impl Into<String>) -> Said {
        Said { text: text.into(), tr: None }
    }
}

/// The keyed pieces of one prompt or notice, by the field each stands for: "title",
/// "message", "instructions", "label", "placeholder", "ack", "error", "body",
/// "choice.<id>", "field.<n>".
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct Texts(pub BTreeMap<String, Tr>);

impl Texts {
    pub fn new() -> Texts {
        Texts::default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds `field` as `key` with `args`.
    pub fn with(mut self, field: &str, key: &str, args: &[(&str, &str)]) -> Texts {
        self.0.insert(field.into(), tr(key, args));
        self
    }

    /// Adds `field` when `said` has a key.
    pub fn said(mut self, field: &str, said: Option<&Said>) -> Texts {
        if let Some(t) = said.and_then(|s| s.tr.clone()) {
            self.0.insert(field.into(), t);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_serialize_as_a_map_of_keys_and_args() {
        let t = Texts::new().with("title", "prompt.sudo.title", &[("host", "web-1")]).with("field.0", "prompt.field.password", &[]).said("error", Some(&Said::plain("from the server")));
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v, serde_json::json!({ "title": { "key": "prompt.sudo.title", "args": { "host": "web-1" } }, "field.0": { "key": "prompt.field.password" } }));
    }
}
