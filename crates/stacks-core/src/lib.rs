//! stacks-core: a local literature library (folders on disk + SQLite index).

pub mod citekey;
pub mod config;
pub mod convert;
pub mod error;
pub mod export;
pub mod fsutil;
pub mod ident;
pub mod index;
pub mod ingest;
pub mod library;
pub mod meta;
pub mod ops;
pub mod outline;
pub mod resolve;
pub mod web;
pub mod worker;

pub use error::{Code, Error, Result};
pub use library::Library;
pub use meta::Meta;
