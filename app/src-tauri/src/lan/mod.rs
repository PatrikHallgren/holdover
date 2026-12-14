//! Desktop and phone sync over Tailscale. The listener stays on port 43720
//! while the app is open and accepts only 100.64.0.0/10 from a paired key.

mod net;
mod state;
mod store;
mod worker;

#[cfg(test)]
mod tests;

pub(crate) use net::{panic_text, report_panic_text};
pub use worker::{arm_listener, LanHub};
