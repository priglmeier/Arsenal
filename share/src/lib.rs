//! Arsenal Share: moves Pesticide changes between Arma Reforger servers.
//!
//! See `Arsenal-Pesticide-Sharing-Plan.md`. This is step 2 of the plan: bans and un-bans between
//! a master and its members. The traffic is not encrypted yet.

pub mod change;
pub mod files;
pub mod net;
pub mod service;
pub mod status;
