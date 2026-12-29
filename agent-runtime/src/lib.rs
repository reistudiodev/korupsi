//! Shared multi-engine AI coding agent runtime for Korupsi plugins
//! (`plugins/makelar-code` and `plugins/korupsi-bot`).
//!
//! Normalizes Claude Code (`stream-json`), Grok Build (ACP), Antigravity
//! (`agy`), OpenAI Codex CLI (`--json`), 15+ generic ACP CLIs (`acp`), Pi RPC
//! (`pi`), OpenAI/Anthropic-compatible API & Ollama/LM Studio (`openai_compat`),
//! and Custom CLI wrappers onto a single [`event::Event`] / [`op::Op`] /
//! [`caps::Capabilities`] model.

pub mod acp;
pub mod acp_registry;
pub mod antigravity;
pub mod caps;
pub mod claude;
pub mod claude_events;
pub mod claude_wire;
pub mod codex;
pub mod codex_app_server;
pub mod compact;
pub mod custom;
pub mod durable;
pub mod engine;
pub mod event;
pub mod ext;
pub mod failover;
pub mod grok;
pub mod hooks;
pub mod host_tools;
pub mod image;
pub mod kind;
pub mod linked;
pub mod mcp_client;
pub mod op;
pub mod openai_compat;
pub mod otel;
pub mod phone_widget;
pub mod pi;
pub mod sandbox;
pub mod skills;
pub mod subagent;
pub mod swarm;
pub mod webhooks;
pub mod workflow;

pub use caps::Capabilities;
pub use engine::{Engine, RuntimeEngine};
pub use event::{AskQuestion, Event, ModelUsageStats, RateLimitUpdate, Todo, TodoStatus};
pub use failover::FailoverPolicy;
pub use image::PreparedImage;
pub use kind::RuntimeKind;
pub use op::{Op, Reply};
