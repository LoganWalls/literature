//! stacks: a local literature library. One folder per item under `items/<citekey>/` is the
//! source of truth; a SQLite index under `.stacks/` (rebuildable at any time) makes it searchable.

/// `err!(NotFound, "no item '{key}'")` builds an [`Error`] with a formatted message.
macro_rules! err {
    ($code:ident, $($fmt:tt)+) => {
        $crate::error::Error::new($crate::error::Code::$code, format!($($fmt)+))
    };
}

/// A regex compiled once on first use.
macro_rules! re {
    ($pat:expr) => {{
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| regex::Regex::new($pat).unwrap())
    }};
}

pub mod citekey;
pub mod config;
pub mod convert;
pub mod error;
pub mod export;
pub mod extension;
pub mod ident;
pub mod index;
pub mod ingest;
pub mod library;
pub mod meta;
pub mod ops;
pub mod outline;
pub mod page;
pub mod remote;
pub mod util;
pub mod web;
pub mod worker;

pub use error::{Code, Error, Result};
pub use library::Library;
pub use meta::Meta;
