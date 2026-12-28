//! OpenTelemetry (OTLP/HTTP JSON) exporter for agent turns and daemon runs.
//!
//! Configured via standard `OTEL_EXPORTER_OTLP_ENDPOINT` / `OTEL_EXPORTER_OTLP_HEADERS` /
//! `OTEL_SERVICE_NAME` environment variables, or `~/.korupsi/otel.json` (`{ "endpoint": "...", "headers": "..." }`).
//! When no endpoint is configured, export calls are zero-cost no-ops.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OtelConfig {
    pub endpoint: String,
    #[serde(default)]
    pub headers: String,
    #[serde(default)]
    pub service_name: String,
}

#[derive(Clone, Debug)]
pub struct TurnSpan {
    pub trace_id: String,
    pub span_id: String,
    pub name: String,
    pub engine: String,
    pub model: String,
    pub session_id: String,
    pub start_unix_ns: u64,
    pub end_unix_ns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
    pub ok: bool,
}

pub fn config_path() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".korupsi").join("otel.json")
}

/// Resolves the active OTEL configuration from env vars (highest precedence)
/// or `~/.korupsi/otel.json`. Returns `None` when no endpoint is configured.
pub fn active_config() -> Option<OtelConfig> {
    if let Ok(ep) = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
        let ep = ep.trim().to_string();
        if !ep.is_empty() {
            return Some(OtelConfig {
                endpoint: ep,
                headers: std::env::var("OTEL_EXPORTER_OTLP_HEADERS").unwrap_or_default(),
                service_name: std::env::var("OTEL_SERVICE_NAME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "korupsi".into()),
            });
        }
    }
    let text = std::fs::read_to_string(config_path()).ok()?;
    let mut cfg: OtelConfig = serde_json::from_str(&text).ok()?;
    if cfg.endpoint.trim().is_empty() {
        return None;
    }
    if cfg.service_name.trim().is_empty() {
        cfg.service_name = "korupsi".into();
    }
    Some(cfg)
}

pub fn save_config(cfg: &OtelConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(cfg).unwrap_or_default()).map_err(|e| e.to_string())
}

pub fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub fn new_ids() -> (String, String) {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let t = now_unix_ns();
    let pid = u64::from(std::process::id());
    let trace_id = format!("{:016x}{:016x}", t ^ (pid << 32), n.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let span_id = format!("{:016x}", (t >> 8) ^ n.wrapping_mul(0xbf58_476d_1ce4_e5b9));
    (trace_id, span_id)
}

/// Parses `OTEL_EXPORTER_OTLP_HEADERS` (`k1=v1,k2=v2`) into `(key, value)` pairs.
pub fn parse_headers(raw: &str) -> Vec<(String, String)> {
    raw.split(',')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            let (k, v) = (k.trim(), v.trim());
            (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Builds an OTLP/HTTP JSON `/v1/traces` payload following GenAI semantic conventions.
pub fn build_otlp_trace_payload(service: &str, span: &TurnSpan) -> Value {
    let attrs = vec![
        json!({ "key": "gen_ai.system", "value": { "stringValue": span.engine } }),
        json!({ "key": "gen_ai.request.model", "value": { "stringValue": span.model } }),
        json!({ "key": "korupsi.session.id", "value": { "stringValue": span.session_id } }),
        json!({ "key": "gen_ai.usage.input_tokens", "value": { "intValue": span.input_tokens.to_string() } }),
        json!({ "key": "gen_ai.usage.output_tokens", "value": { "intValue": span.output_tokens.to_string() } }),
        json!({ "key": "gen_ai.usage.cache_read_input_tokens", "value": { "intValue": span.cache_read_tokens.to_string() } }),
        json!({ "key": "gen_ai.response.cost_usd", "value": { "doubleValue": span.cost_usd } }),
    ];
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": service } },
                    { "key": "telemetry.sdk.name", "value": { "stringValue": "korupsi-otel" } }
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "korupsi.agent" },
                "spans": [{
                    "traceId": span.trace_id,
                    "spanId": span.span_id,
                    "name": span.name,
                    "kind": 1,
                    "startTimeUnixNano": span.start_unix_ns.to_string(),
                    "endTimeUnixNano": span.end_unix_ns.to_string(),
                    "attributes": attrs,
                    "status": { "code": if span.ok { 1 } else { 2 } }
                }]
            }]
        }]
    })
}

/// Exports `span` asynchronously to the configured OTLP/HTTP collector.
/// Returns immediately if no collector is configured.
pub fn export_turn_span_async(span: TurnSpan) {
    let Some(cfg) = active_config() else { return };
    std::thread::spawn(move || {
        let _ = send_otlp(&cfg, &span);
    });
}

fn send_otlp(cfg: &OtelConfig, span: &TurnSpan) -> Result<(), String> {
    let base = cfg.endpoint.trim_end_matches('/');
    let url = if base.ends_with("/v1/traces") {
        base.to_string()
    } else {
        format!("{base}/v1/traces")
    };
    let payload = build_otlp_trace_payload(&cfg.service_name, span).to_string();
    let mut cmd = Command::new("curl");
    cmd.args(["-fsS", "--max-time", "5", "-X", "POST", "-H", "Content-Type: application/json"]);
    for (k, v) in parse_headers(&cfg.headers) {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.args(["--data-binary", "@-", &url]);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let _ = child.wait();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_spec_compliant_otlp_trace_payload() {
        let (trace_id, span_id) = new_ids();
        assert_eq!(trace_id.len(), 32);
        assert_eq!(span_id.len(), 16);
        let span = TurnSpan {
            trace_id: trace_id.clone(),
            span_id: span_id.clone(),
            name: "agent.turn".into(),
            engine: "claude".into(),
            model: "claude-sonnet-4-5".into(),
            session_id: "sess-1".into(),
            start_unix_ns: 1_000,
            end_unix_ns: 2_000,
            input_tokens: 500,
            output_tokens: 120,
            cache_read_tokens: 300,
            cost_usd: 0.0042,
            ok: true,
        };
        let v = build_otlp_trace_payload("korupsi", &span);
        assert_eq!(v["resourceSpans"][0]["resource"]["attributes"][0]["value"]["stringValue"], "korupsi");
        let s = &v["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(s["traceId"], trace_id);
        assert_eq!(s["name"], "agent.turn");
        assert_eq!(s["status"]["code"], 1);
    }

    #[test]
    fn parses_otlp_headers() {
        let h = parse_headers("Authorization=Bearer tok, x-org=acme");
        assert_eq!(h, vec![("Authorization".into(), "Bearer tok".into()), ("x-org".into(), "acme".into())]);
    }
}
