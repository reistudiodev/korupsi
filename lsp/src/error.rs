//! Why a language server request failed.

/// A failed language server start or request.
#[derive(Debug, thiserror::Error)]
pub enum LspError {
    /// The server's program couldn't be started.
    #[error("{label} couldn't start: {source}")]
    Start {
        label: String,
        #[source]
        source: std::io::Error,
    },
    /// No server is configured, or running, for the file's language.
    #[error("No language server for this file.")]
    NoServer,
    /// The server didn't answer `method` in time.
    #[error("The language server didn't answer `{0}`.")]
    Timeout(&'static str),
    /// The server's process ended.
    #[error("The language server has stopped.")]
    Stopped,
    /// The server answered with an error (its message).
    #[error("{0}")]
    Server(String),
}

/// Callers that show errors as text can still use `?`.
impl From<LspError> for String {
    fn from(e: LspError) -> Self {
        e.to_string()
    }
}
