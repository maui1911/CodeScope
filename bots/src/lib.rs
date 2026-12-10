//! The bot host: keeps bots, their connectors, cases and wakes. See `docs/bots/README.md`.

pub mod cases;
pub mod config;
pub mod origin;
pub mod paths;
pub mod router;
pub mod store;
pub mod time;
pub mod wakes;

#[cfg(test)]
mod tests;
