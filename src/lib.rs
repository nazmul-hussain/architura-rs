//! A live, animated map of any system's architecture, drawn from its logs.
//!
//! Most people want the program: `cargo install architura`, then `architura`. As a library there is
//!
//! - [`client`], to name the steps of a Rust program;
//! - [`Server`], [`Config`] and [`Adapter`], to run Architura inside a program of your own.
//!
//! Everything is written with the standard library only.

mod adapter;
mod advice;
#[doc(hidden)]
pub mod cli;
pub mod client;
mod config;
mod connect;
mod db;
mod demo;
mod http;
mod infer;
mod inflate;
#[doc(hidden)]
pub mod json;
mod learn;
mod limits;
mod otlp;
mod proxy;
#[doc(hidden)]
pub mod regex;
mod secret;
mod server;
mod sources;
mod step;
mod store;
mod sys;
mod system;
mod text;
mod time;
mod toml;
mod understand;

pub use adapter::{Adapter, Answer};
pub use config::{Config, Place, Proxy, Source};
pub use server::Server;
pub use step::*;
pub use system::System;
pub use text::Line;
