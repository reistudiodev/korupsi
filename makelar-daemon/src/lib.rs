//! Headless background daemon, ACP server, local Web UI, JSONL RPC, and
//! secret-redacted `/share` exporter for Makelar Code.

pub mod acp_server;
pub mod client;
pub mod daemon;
pub mod desktop;
pub mod live;
pub mod projects;
pub mod protocol;
pub mod rpc;
pub mod service;
pub mod share;
pub mod ssh;
pub mod threads;
pub mod web;
pub mod workflows;
