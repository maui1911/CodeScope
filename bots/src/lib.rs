//! The bot host: keeps bots, their connectors, cases and wakes. See `docs/bots/README.md`.

/// What `--version` prints: the crate's version and a hash of the sources it was built from, so
/// two builds of one commit say the same and builds of two commits do not.
pub const VERSION: &str = concat!(
    "codescope-bots ",
    env!("CARGO_PKG_VERSION"),
    " (build ",
    env!("CODESCOPE_BOTS_BUILD"),
    ")"
);

pub mod actions;
pub mod ansible;
pub mod api;
pub mod attach;
pub mod cases;
pub mod character;
pub mod chief;
pub mod cron;
pub mod claude;
pub mod code;
pub mod config;
pub mod connection;
pub mod connectors;
pub mod ctl;
pub mod db;
pub mod devices;
pub mod door;
pub mod board;
pub mod drafts;
pub mod evidence;
pub mod egress;
pub mod files;
pub mod freescout;
pub mod gateway;
pub mod git;
pub mod governor;
pub mod history;
pub mod hook;
pub mod hooks;
pub mod imap;
pub mod instructions;
pub mod kuma;
mod listener;
pub mod mail;
pub mod mcp;
pub mod memory;
pub mod origin;
pub mod overview;
pub mod passkey;
pub mod paths;
pub mod phone;
pub mod policy;
pub mod newborn;
pub mod proposals;
pub mod publish;
pub mod reach;
pub mod reads;
pub mod remote;
pub mod router;
pub mod runner;
pub mod runs;
pub mod schedules;
pub mod sandbox;
pub mod sending;
#[cfg(unix)]
pub mod slots;
pub mod serve;
pub mod store;
pub mod stream;
pub mod sync;
pub mod talks;
pub mod tickets;
pub mod time;
pub mod tools;
pub mod usage;
pub mod verify;
pub mod views;
pub mod wakes;
pub mod webhook;
pub mod wire;
pub mod written;

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod tests;
