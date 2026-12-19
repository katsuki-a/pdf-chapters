//! `pdf-splitter` library crate: pure safe Rust PDF outline splitter.

#![forbid(unsafe_code)]

pub mod cli;
pub mod error;
pub mod pdf;
pub mod sanitize;
pub mod splitter;
