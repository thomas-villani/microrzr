//! microrzr: a tiny replacement for Razer Synapse (lighting, macros, signals).
//!
//! Two binaries share this library: `microrzr` (the command line) and `microrzrd`
//! (the background daemon, which has no console window).

pub mod log;

pub mod bindings;
pub mod claude;
pub mod config;
pub mod daemon;
pub mod device;
pub mod gestures;
pub mod git;
pub mod input;
pub mod keys;
pub mod layout;
pub mod lighting;
pub mod macros;
pub mod prompt;
pub mod service;
pub mod terminal;
pub mod tray;
pub mod wheel;
pub mod win;
