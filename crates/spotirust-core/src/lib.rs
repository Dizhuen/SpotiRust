//! Zero-dependency core primitives for SpotiRust (LG webOS 3.5, rustc 1.63.0).

pub mod cache;
pub mod config;
pub mod crypto;
pub mod error;
pub mod http;
pub mod i18n;
pub mod jpeg;
pub mod json;
pub mod models;
pub mod qr;

pub use error::{Error, Result};
