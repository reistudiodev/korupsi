//! Wire types between plugin-host and a plugin: JSON-RPC 2.0, one message
//! per line on stdin/stdout.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bumped only on incompatible changes; sent in `initialize`.
pub const PROTOCOL_VERSION: u32 = 1;

/// A message from the host. Requests carry an `id` and expect a response;
/// notifications (`ui:event`) don't.
#[derive(Debug, Deserialize)]
pub struct Incoming {
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct Notification<'a> {
    pub jsonrpc: &'static str,
    pub method: &'a str,
    pub params: Value,
}

/// `initialize` params.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    #[serde(default)]
    pub protocol_version: u32,
    #[serde(default)]
    pub host_version: String,
    /// The workspace folder, when the user let this plugin read it. The
    /// plugin also runs in it (current directory), so relative paths work.
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub permissions: GrantedPermissions,
    /// Private folder for the plugin's own files (kept across runs).
    #[serde(default)]
    pub data_directory: Option<String>,
}

/// What the user allowed. Everything else is blocked by the sandbox.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GrantedPermissions {
    /// "none", "read" or "readwrite".
    pub workspace: String,
    pub network: bool,
    /// Not sandboxed: anything the user's account can do.
    pub full_access: bool,
    /// The editor API ([`crate::editor`]): "none", "read" or "edit".
    pub editor: String,
}
