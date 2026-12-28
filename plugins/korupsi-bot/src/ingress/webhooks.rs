//! The loopback webhook receiver, shared with Makelar Code
//! (`agent_runtime::webhooks`). Korupsi Bot's port stays
//! `127.0.0.1:8800` (`KORUPSI_BOT_WEBHOOK_PORT`).

pub use agent_runtime::webhooks::*;

/// Korupsi Bot's port: `KORUPSI_BOT_WEBHOOK_PORT`, else `configured`.
pub fn effective_port(configured: u16) -> u16 {
    agent_runtime::webhooks::port_from_env("KORUPSI_BOT_WEBHOOK_PORT", configured)
}
