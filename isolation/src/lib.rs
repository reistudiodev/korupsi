//! Korupsi Isolation Mode: container/microVM runtime abstraction
//! (Kiri priority #1 + OrbStack/Colima/Docker Desktop), hardened container
//! lifecycle, safe ingest (Git URL / Archive / Local Folder with symlink & git
//! hook sanitization), host UDS egress proxy, and orphan container reaper.

pub mod accounts;
pub mod agent_bridge;
pub mod apple_container;
pub mod client;
pub mod docker_compat;
pub mod egress;
pub mod egress_proxy;
pub mod engines;
pub mod error;
pub mod exec_bridge;
pub mod ingest;
pub mod llm_proxy;
pub mod net_gate;
pub mod policy;
pub mod port_forward;
pub mod protocol;
pub mod reaper;
pub mod risk_scanner;
pub mod runtime;

pub use agent_bridge::{
    ensure_engine_allowed_in_isolation, looks_like_real_api_key, ContainerToolExecutor,
    IsolatedAgentAuth, IsolatedCliAgentSpec,
};
pub use apple_container::{build_apple_create_args, AppleContainerRuntime};
pub use client::{IsoClient, IsoSession, SessionHealth, SessionWatch};
pub use docker_compat::DockerCompatRuntime;
pub use egress::{
    export_patch, host_proxied_push, push_bundle_via_bare_host_repo, safe_apply_patch_to_host,
};
pub use egress_proxy::{EgressPolicy, EgressProxy};
pub use error::{IsolationError, Result};
pub use exec_bridge::{
    format_in_container, formatter_for_rel_path, ContainerFormatterCmd, IsolatedLspSpec,
    IsolatedTerminalSpec, LspUriTranslator,
};
pub use ingest::{IngestReport, IngestSource};
pub use engines::{
    ensure_agy, AGY_BUILD, AGY_HOSTS, AGY_IN_CONTAINER, engine_in_container, read_marker, write_marker, MARKER_FILE, ensure_claude, ensure_codex, ensure_npm_engine, launch_in_container, launch_with_account, npm_engine, rehost,
    rehost_agy, rehost_claude, rehost_codex, ContainerTarget, NpmEngine, CLAUDE_HOSTS, CLAUDE_IN_CONTAINER,
    CODEX_HOSTS, CODEX_IN_CONTAINER,
};
pub use net_gate::{find_bridge_binary, BridgeHandle, NetEvent, NetGate, NetReason, NetVerdict};
pub use llm_proxy::{LlmAuditEntry, LlmProxy, LlmProxyConfig, LlmProxyGuard, ProxyDecision};
pub use policy::{
    detect_stack_from_folder, DetectedStack, ImagePreset, IsolationConfig, NetworkProfile,
    ResourceLimits,
};
pub use port_forward::{LoopbackForwarder, PreviewFilterPolicy, PreviewProxyFilter};
pub use protocol::{FsEntry, GitStatusEntry, IsoRequest, IsoResponse, ListeningPort, SearchMatch};
pub use reaper::{ReapReport, Reaper};
pub use risk_scanner::{
    scan_unified_diff, validate_patch_for_host_apply, DiffScanReport, RiskFinding, RiskLevel,
};
pub use runtime::{
    ContainerId, ContainerRuntime, ContainerState, ExecOutput, ManagedContainer, RuntimeInfo, RuntimeKind,
    RuntimeProvider,
};

/// Auto-detects the best available isolation runtime on this machine:
/// **Kiri (priority #1) → Apple `container` (macOS 26+) → OrbStack → Colima → Docker**.
pub fn detect_best_runtime() -> Result<std::sync::Arc<dyn ContainerRuntime>> {
    if let Ok(rt) = DockerCompatRuntime::detect() {
        if rt.provider().kind == RuntimeKind::Kiri {
            return Ok(std::sync::Arc::new(rt));
        }
        if let Ok(apple) = AppleContainerRuntime::detect() {
            return Ok(std::sync::Arc::new(apple));
        }
        return Ok(std::sync::Arc::new(rt));
    }
    if let Ok(apple) = AppleContainerRuntime::detect() {
        return Ok(std::sync::Arc::new(apple));
    }
    Err(IsolationError::RuntimeNotFound)
}
