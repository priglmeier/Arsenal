//! Arsenal Share: moves Pesticide changes between Arma Reforger servers.
//!
//! See `Arsenal-Pesticide-Sharing-Plan.md`. It shares bans and un-bans between a master and its
//! members, with one-time join codes, a list of allowed servers, and a Backup Master.
//! All traffic is encrypted.

pub mod allowed;
pub mod backup;
pub mod change;
pub mod clock;
pub mod commands;
pub mod files;
pub mod group;
pub mod identity;
pub mod log;
pub mod net;
pub mod random;
pub mod service;
pub mod status;
