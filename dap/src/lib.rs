//! Debugging through the Debug Adapter Protocol: the Rust twin of the
//! macOS app's `Debug/` folder (`DAPClient`, `DAPMessage`,
//! `DebugAdapterResolver`, `DebugProcess`, `DebugPreLaunch`,
//! `BreakpointStore`). The session UI stays in each app.

pub mod breakpoints;
pub mod client;
pub mod env;
pub mod error;
pub mod framer;
pub mod launch;
pub mod prelaunch;

pub use client::{DapClient, DapEvent, Pending};
pub use error::DapError;
pub use launch::{Adapter, AdapterDefinition, LaunchConfiguration, Resolution};
