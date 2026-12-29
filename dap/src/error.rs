//! Why a debug adapter start or request failed.

/// A failed debug adapter start or request.
#[derive(Debug, thiserror::Error)]
pub enum DapError {
    /// The adapter couldn't be started or reached (`what` went wrong).
    #[error("{what}")]
    Start {
        what: String,
        #[source]
        source: Option<std::io::Error>,
    },
    /// The adapter's process ended.
    #[error("The debug adapter has exited.")]
    Exited,
    /// The adapter didn't answer in time.
    #[error("The debug adapter didn't answer.")]
    Timeout,
    /// The adapter answered with an error (its message).
    #[error("{0}")]
    Adapter(String),
}

/// Callers that show errors as text can still use `?`.
impl From<DapError> for String {
    fn from(e: DapError) -> Self {
        e.to_string()
    }
}

/// A start failure with no OS error behind it.
pub(crate) fn start(what: impl Into<String>) -> DapError {
    DapError::Start { what: what.into(), source: None }
}
