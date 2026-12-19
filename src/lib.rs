//! `pdf-chapters` library crate: pure safe Rust PDF outline splitter.

#![forbid(unsafe_code)]

pub mod cli;
pub mod config;
pub mod error;
pub mod matter;
pub mod pdf;
pub mod regex_lite;
pub mod sanitize;
pub mod splitter;
pub mod verify;
