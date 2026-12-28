//! Local ingress & external access bridges for Korupsi Bot:
//! - `webhooks`: dedicated HTTP webhook listener (`127.0.0.1:8800`)
//! - `bot_api`: optional per-bot bearer HTTP API (`127.0.0.1:8801`, off by default)
//! - `external_mcp`: restricted stdio MCP server (`korupsi-bot --external-mcp`)
//! - `cli`: headless `korupsi-bot run` / `korupsi-bot team apply`
//! - `phone_bridge`: Korupsi Mobile Companion pairing & Inbox/chat forwarding

pub mod bot_api;
pub mod cli;
pub mod external_mcp;
pub mod phone_bridge;
pub mod webhooks;
