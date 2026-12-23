//! Arsenal Share: moves Pesticide changes between Arma Reforger servers.
//!
//! See `Arsenal-Pesticide-Sharing-Plan.md`. This is steps 2 and 3 of the plan: bans and un-bans between
//! a master and its members, with one-time join codes and a list of allowed servers.
//! The traffic is not encrypted yet.

pub mod allowed;
pub mod change;
pub mod commands;
pub mod files;
pub mod net;
pub mod random;
pub mod service;
pub mod status;
