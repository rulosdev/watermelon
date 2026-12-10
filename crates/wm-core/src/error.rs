use serde::Serialize;

/// Errors returned by the core. They serialize to `{ kind, message }` so the
/// UI can branch on `kind` without parsing text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("The vault is locked")]
    Locked,
    #[error("No vault exists yet")]
    NoVault,
    #[error("A vault already exists")]
    VaultExists,
    #[error("Wrong master password")]
    WrongPassword,
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("Host key verification failed: {0}")]
    HostKey(String),
    #[error("Authentication failed: {0}")]
    Auth(String),
    #[error("Cancelled")]
    Cancelled,
    /// The secure prompt window for a question could not be opened.
    #[error("The Watermelon prompt window could not open: {0}")]
    PromptWindow(String),
    /// The user chose "Forgot your password?" in the unlock window.
    #[error("Forgot the master password")]
    ForgotPassword,
    #[error("The remote file changed since it was opened")]
    Conflict,
    #[error("Connection failed: {0}")]
    Connection(String),
    #[error("SFTP error: {0}")]
    Sftp(String),
    #[error("Unsafe path from the server: {0}")]
    UnsafePath(String),
    #[error("Timed out: {0}")]
    Timeout(String),
    /// The operation only uses an open connection, and there is none.
    #[error("Not connected to this server")]
    NotConnected,
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("Data error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("SSH error: {0}")]
    Ssh(#[from] russh::Error),
    #[error("Key error: {0}")]
    Key(String),
    #[error("Crypto error")]
    Crypto,
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Locked => "locked",
            Error::NoVault => "noVault",
            Error::VaultExists => "vaultExists",
            Error::WrongPassword => "wrongPassword",
            Error::NotFound(_) => "notFound",
            Error::Invalid(_) => "invalid",
            Error::HostKey(_) => "hostKey",
            Error::Auth(_) => "auth",
            Error::Cancelled => "cancelled",
            Error::PromptWindow(_) => "promptWindow",
            Error::ForgotPassword => "forgotPassword",
            Error::Conflict => "conflict",
            Error::Connection(_) => "connection",
            Error::Sftp(_) => "sftp",
            Error::UnsafePath(_) => "unsafePath",
            Error::Timeout(_) => "timeout",
            Error::NotConnected => "notConnected",
            Error::Io(_) => "io",
            Error::Serde(_) => "data",
            Error::Ssh(_) => "ssh",
            Error::Key(_) => "key",
            Error::Crypto => "crypto",
            Error::Other(_) => "other",
        }
    }
}

impl Error {
    /// The variable part of the message, for kinds whose fixed part the UI translates
    /// ("Connection failed: {detail}"). None for kinds whose whole text is specific
    /// (`invalid`, `io`, `other`) or fixed (`locked`, `cancelled`…).
    pub fn detail(&self) -> Option<String> {
        match self {
            Error::NotFound(d) | Error::HostKey(d) | Error::Auth(d) | Error::PromptWindow(d) | Error::Connection(d) | Error::Sftp(d) | Error::UnsafePath(d) | Error::Timeout(d) | Error::Key(d) => Some(d.clone()),
            Error::Serde(e) => Some(e.to_string()),
            Error::Ssh(e) => Some(e.to_string()),
            _ => None,
        }
    }
}

impl From<russh_sftp::client::error::Error> for Error {
    fn from(e: russh_sftp::client::error::Error) -> Self {
        Error::Sftp(e.to_string())
    }
}

impl From<russh::keys::Error> for Error {
    fn from(e: russh::keys::Error) -> Self {
        Error::Key(e.to_string())
    }
}

impl From<russh::keys::ssh_key::Error> for Error {
    fn from(e: russh::keys::ssh_key::Error) -> Self {
        Error::Key(e.to_string())
    }
}

impl Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("Error", 3)?;
        st.serialize_field("kind", self.kind())?;
        st.serialize_field("message", &self.to_string())?;
        st.serialize_field("detail", &self.detail())?;
        st.end()
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn invalid(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_their_detail_apart_for_the_ui_to_translate() {
        let v = serde_json::to_value(Error::Connection("connection refused".into())).unwrap();
        assert_eq!(v["kind"], "connection");
        assert_eq!(v["message"], "Connection failed: connection refused");
        assert_eq!(v["detail"], "connection refused");
        let v = serde_json::to_value(Error::Locked).unwrap();
        assert_eq!(v["kind"], "locked");
        assert!(v["detail"].is_null(), "fixed text: nothing to fill in");
        let v = serde_json::to_value(invalid("The port must be 1–65535")).unwrap();
        assert_eq!((v["message"].as_str(), v["detail"].is_null()), (Some("The port must be 1–65535"), true), "specific text stays in message");
    }
}
