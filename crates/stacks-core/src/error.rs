use std::fmt;

/// Machine-readable error category, surfaced as `error.code` in `--json` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    NotFound,
    Invalid,
    Conflict,
    Network,
    Converter,
    Config,
    Io,
    Index,
    NotReady,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::NotFound => "not_found",
            Code::Invalid => "invalid_input",
            Code::Conflict => "conflict",
            Code::Network => "network",
            Code::Converter => "converter",
            Code::Config => "config",
            Code::Io => "io",
            Code::Index => "index",
            Code::NotReady => "not_ready",
        }
    }

    /// Process exit code for this error category.
    pub fn exit_code(self) -> i32 {
        match self {
            Code::NotFound => 3,
            Code::Invalid => 2,
            Code::Conflict => 4,
            Code::NotReady => 5,
            _ => 1,
        }
    }
}

#[derive(Debug)]
pub struct Error {
    pub code: Code,
    pub message: String,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
        }
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::new(Code::NotFound, m)
    }
    pub fn invalid(m: impl Into<String>) -> Self {
        Self::new(Code::Invalid, m)
    }
    pub fn conflict(m: impl Into<String>) -> Self {
        Self::new(Code::Conflict, m)
    }
    pub fn network(m: impl Into<String>) -> Self {
        Self::new(Code::Network, m)
    }
    pub fn converter(m: impl Into<String>) -> Self {
        Self::new(Code::Converter, m)
    }
    pub fn config(m: impl Into<String>) -> Self {
        Self::new(Code::Config, m)
    }
    pub fn not_ready(m: impl Into<String>) -> Self {
        Self::new(Code::NotReady, m)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::new(Code::Io, e.to_string())
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::new(Code::Index, format!("index: {e}"))
    }
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::new(Code::Network, e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::new(Code::Invalid, format!("json: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Attach context to an io/other error.
pub trait Context<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Into<Error>> Context<T> for std::result::Result<T, E> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| {
            let e: Error = e.into();
            Error::new(e.code, format!("{}: {}", what(), e.message))
        })
    }
}
