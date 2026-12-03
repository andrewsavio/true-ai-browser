use thiserror::Error;

/// Crate-wide result alias for True AI Browser operations.
pub type Result<T> = std::result::Result<T, BrowserError>;

/// Structured, typed error hierarchy across all Phase 1 layers.
#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("persona coherence violation: {0}")]
    PersonaCoherence(String),

    #[error("unknown persona: {0}")]
    UnknownPersona(String),

    #[error("TLS error (mtu_suspected={mtu_suspected}): {message}")]
    Tls {
        message: String,
        mtu_suspected: bool,
    },

    #[error("fingerprint parse error: {0}")]
    FingerprintParse(String),

    #[error("HTTP/2 protocol error: {0}")]
    Http2(String),

    #[error("HTTP/1.1 protocol error: {0}")]
    Http1(String),

    #[error("header coherence error: {0}")]
    HeaderCoherence(String),

    #[error("proxy error (status={status:?}): {message}")]
    Proxy {
        message: String,
        status: Option<u16>,
    },

    #[error(
        "OS coherence violation: expected {expected_os}, observed {observed_os} (ja4t={ja4t:?})"
    )]
    OsCoherenceViolation {
        expected_os: String,
        observed_os: String,
        ja4t: Option<String>,
    },

    #[error("connection or proxy pool exhausted: {0}")]
    PoolExhausted(String),

    #[error("redirect error: {0}")]
    Redirect(String),

    #[error("decompression error: {0}")]
    Decompression(String),

    #[error("decompression limit exceeded: max {limit} bytes")]
    DecompressionLimitExceeded { limit: usize },

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("operation cancelled")]
    Cancelled,
    #[error("browser session is closed")]
    SessionClosed,
    #[error("JavaScript error: {0}")]
    JavaScript(String),
    #[error("JavaScript execution timed out")]
    JavaScriptTimeout,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("configuration error: {0}")]
    Config(String),
}

impl BrowserError {
    pub fn persona_coherence(msg: impl Into<String>) -> Self {
        Self::PersonaCoherence(msg.into())
    }

    pub fn unknown_persona(id: impl Into<String>) -> Self {
        Self::UnknownPersona(id.into())
    }

    pub fn tls(msg: impl Into<String>, mtu_suspected: bool) -> Self {
        Self::Tls {
            message: msg.into(),
            mtu_suspected,
        }
    }

    pub fn proxy(msg: impl Into<String>, status: Option<u16>) -> Self {
        Self::Proxy {
            message: msg.into(),
            status,
        }
    }

    pub fn os_coherence(
        expected: impl Into<String>,
        observed: impl Into<String>,
        ja4t: Option<String>,
    ) -> Self {
        Self::OsCoherenceViolation {
            expected_os: expected.into(),
            observed_os: observed.into(),
            ja4t,
        }
    }

    pub fn config(msg: impl Into<String>) -> Self {
        Self::Config(msg.into())
    }

    pub fn invalid_input(msg: impl Into<String>) -> Self {
        Self::InvalidInput(msg.into())
    }

    pub fn is_mtu_suspected(&self) -> bool {
        matches!(
            self,
            Self::Tls {
                mtu_suspected: true,
                ..
            }
        )
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    pub fn is_coherence_violation(&self) -> bool {
        matches!(
            self,
            Self::PersonaCoherence(_)
                | Self::HeaderCoherence(_)
                | Self::OsCoherenceViolation { .. }
        )
    }
}

impl From<url::ParseError> for BrowserError {
    fn from(err: url::ParseError) -> Self {
        Self::InvalidInput(err.to_string())
    }
}

impl From<serde_json::Error> for BrowserError {
    fn from(err: serde_json::Error) -> Self {
        Self::Config(err.to_string())
    }
}
