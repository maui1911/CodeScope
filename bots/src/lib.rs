//! The bot host: keeps bots, their connectors, cases and wakes. See `docs/bots/README.md`.

pub mod api;
pub mod cases;
pub mod claude;
pub mod config;
pub mod ctl;
pub mod db;
pub mod devices;
pub mod docker;
pub mod door;
pub mod egress;
pub mod git;
pub mod hook;
pub mod instructions;
pub mod mcp;
pub mod memory;
pub mod origin;
pub mod paths;
pub mod policy;
pub mod reads;
pub mod router;
pub mod runner;
pub mod sandbox;
pub mod serve;
pub mod store;
pub mod stream;
pub mod time;
pub mod tools;
pub mod views;
pub mod wakes;
pub mod wire;
pub mod written;

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod tests;
