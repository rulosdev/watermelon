//! The system's SSH agent. On Unix, the socket `SSH_AUTH_SOCK` names. On Windows, the
//! named pipe `SSH_AUTH_SOCK` names (Git for Windows, 1Password and others can set one),
//! then the agent that comes with Windows' OpenSSH (`\\.\pipe\openssh-ssh-agent`), then
//! Pageant.

use russh::keys::agent::client::{AgentClient, AgentStream};

/// A connection to the agent, whatever carries it.
pub(crate) type Stream = Box<dyn AgentStream + Send + Unpin>;

fn no_agent() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotFound, "no SSH agent is running")
}

/// Opens a new connection to the agent.
#[cfg(unix)]
pub(crate) async fn connect() -> std::io::Result<Stream> {
    let path = std::env::var_os("SSH_AUTH_SOCK").filter(|p| !p.is_empty()).ok_or_else(no_agent)?;
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}

/// Opens a new connection to the agent.
#[cfg(windows)]
pub(crate) async fn connect() -> std::io::Result<Stream> {
    for pipe in pipes() {
        match open_pipe(&pipe).await {
            Ok(p) => return Ok(Box::new(p)),
            Err(e) => log::debug!("SSH agent pipe {}: {e}", pipe.to_string_lossy()),
        }
    }
    match pageant::PageantStream::new().await {
        Ok(s) => Ok(Box::new(s)),
        Err(e) => {
            log::debug!("Pageant: {e}");
            Err(no_agent())
        }
    }
}

/// An agent client on a new connection.
pub(crate) async fn client() -> std::io::Result<AgentClient<Stream>> {
    Ok(AgentClient::connect(connect().await?))
}

/// The pipes to try, in order: the one `SSH_AUTH_SOCK` names, then OpenSSH's own.
#[cfg(windows)]
fn pipes() -> Vec<std::ffi::OsString> {
    const OPENSSH: &str = r"\\.\pipe\openssh-ssh-agent";
    let named = std::env::var_os("SSH_AUTH_SOCK").filter(|s| s.to_string_lossy().to_ascii_lowercase().starts_with(r"\\.\pipe\"));
    named.into_iter().chain(std::iter::once(OPENSSH.into())).collect()
}

/// Opens a pipe, waiting a little while every instance of it is busy with another client.
#[cfg(windows)]
async fn open_pipe(name: &std::ffi::OsStr) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let mut tries = 0;
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && tries < 20 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
}
