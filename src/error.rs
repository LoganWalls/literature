use serde::Serialize;
use std::fmt;

/// Error category: reported as `error.code` and mapped to the process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidInput,
    NotFound,
    Conflict,
    NotReady,
    /// A web request from somewhere `stacks serve` does not answer to.
    Forbidden,
    Network,
    Converter,
    Config,
    Io,
    Index,
}

impl Code {
    pub fn exit_code(self) -> i32 {
        match self {
            Code::InvalidInput => 2,
            Code::NotFound => 3,
            Code::Conflict => 4,
            Code::NotReady => 5,
            _ => 1,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Error {
    pub code: Code,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Error {
        Error {
            code,
            message: message.into(),
        }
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
        Error::new(Code::InvalidInput, format!("json: {e}"))
    }
}
