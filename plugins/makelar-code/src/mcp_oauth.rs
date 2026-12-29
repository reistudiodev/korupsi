//! Signing in to remote MCP servers for the engines that aren't Claude
//! Code (it signs in on its own): the MCP authorization
//! flow — the server's metadata, a client registered on the fly, PKCE in
//! the browser with the answer on a loopback port — then the token in the
//! vault, sent as `Authorization: Bearer`, and refreshed in the background
//! before it runs out. A server that doesn't let apps register gets the
//! client set by hand in its config (`oauth.clientId` / `clientSecret` /
//! `issuer`).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The vault scope tokens live in (with the MCP servers' other secrets).
const SCOPE: &str = "makelar-mcp";
/// How long the browser has to come back.
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);

/// A server's sign-in, as kept in the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpOAuthToken {
    pub server: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds it stops working (0: not said).
    pub expires_at: u64,
    pub token_endpoint: String,
    pub client_id: String,
    /// A client set by hand may have a secret; refreshing needs it too.
    pub client_secret: Option<String>,
    /// The server's address (`resource` in the token requests).
    pub resource: String,
}

impl McpOAuthToken {
    /// True when the token expires within 5 minutes and has a refresh token.
    pub fn needs_refresh(&self, now_secs: u64) -> bool {
        self.refresh_token.is_some() && self.expires_at > 0 && now_secs + 300 >= self.expires_at
    }

    fn to_json(&self) -> Value {
        json!({
            "access_token": self.access_token, "refresh_token": self.refresh_token, "expires_at": self.expires_at,
            "token_endpoint": self.token_endpoint, "client_id": self.client_id, "client_secret": self.client_secret, "resource": self.resource,
        })
    }

    fn from_json(server: &str, v: &Value) -> Option<Self> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Some(McpOAuthToken {
            server: server.to_owned(),
            access_token: v["access_token"].as_str().filter(|t| !t.is_empty())?.to_owned(),
            refresh_token: v["refresh_token"].as_str().map(String::from),
            expires_at: v["expires_at"].as_u64().unwrap_or(0),
            token_endpoint: s("token_endpoint"),
            client_id: s("client_id"),
            client_secret: v["client_secret"].as_str().map(String::from),
            resource: s("resource"),
        })
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn secret_name(server: &str) -> String {
    korupsi_vault::sanitize_name(&format!("oauth_{server}"))
}

pub fn load(vault_root: &Path, server: &str) -> Option<McpOAuthToken> {
    let text = korupsi_vault::Vault::open(vault_root, SCOPE).get(&secret_name(server)).ok()??;
    McpOAuthToken::from_json(server, &serde_json::from_str(&text).ok()?)
}

fn save(vault_root: &Path, token: &McpOAuthToken) -> Result<(), String> {
    korupsi_vault::Vault::open(vault_root, SCOPE).set(&secret_name(&token.server), &token.to_json().to_string()).map(|_| ()).map_err(String::from)
}

/// Signs out: the token is forgotten here (the server may still list it).
pub fn forget(vault_root: &Path, server: &str) -> Result<(), String> {
    korupsi_vault::Vault::open(vault_root, SCOPE).delete(&secret_name(server)).map(|_| ()).map_err(String::from)
}

/// `https://host:port` of `url`.
pub fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
    Some(format!("{scheme}://{host}"))
}

/// One HTTP call through curl: `form` sends `application/x-www-form-urlencoded`,
/// `body` JSON. The answer's JSON.
fn http(method: &str, url: &str, body: Option<&Value>, form: Option<&[(&str, &str)]>) -> Result<Value, String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-sS", "-L", "--max-time", "30", "-X", method, "-H", "Accept: application/json"]);
    let encoded;
    if let Some(form) = form {
        encoded = form.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&");
        cmd.args(["-H", "Content-Type: application/x-www-form-urlencoded", "--data-binary", "@-"]);
    } else if body.is_some() {
        encoded = body.map(Value::to_string).unwrap_or_default();
        cmd.args(["-H", "Content-Type: application/json", "--data-binary", "@-"]);
    } else {
        encoded = String::new();
    }
    cmd.arg(url).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(encoded.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|_| format!("{url} didn't answer with JSON"))
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where to sign in: (authorization, token, registration) endpoints,
/// from the server's protected-resource metadata, else its own origin's
/// authorization-server metadata, else the spec's default paths.
fn endpoints(url: &str, issuer: Option<&str>) -> Result<(String, String, Option<String>), String> {
    let base = origin(url).ok_or("That server's address isn't a URL.")?;
    let issuer = match issuer {
        Some(i) => i.trim_end_matches('/').to_owned(),
        None => http("GET", &format!("{base}/.well-known/oauth-protected-resource"), None, None)
            .ok()
            .and_then(|v| v["authorization_servers"][0].as_str().map(|s| s.trim_end_matches('/').to_owned()))
            .unwrap_or(base.clone()),
    };
    let meta = http("GET", &format!("{issuer}/.well-known/oauth-authorization-server"), None, None).unwrap_or(Value::Null);
    let pick = |k: &str, default: &str| meta[k].as_str().map(String::from).unwrap_or_else(|| format!("{issuer}{default}"));
    Ok((pick("authorization_endpoint", "/authorize"), pick("token_endpoint", "/token"), Some(pick("registration_endpoint", "/register"))))
}

/// 32 random bytes as base64url (the PKCE verifier and `state`).
fn random_token() -> String {
    let mut bytes = [0u8; 32];
    let filled = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    if !filled {
        let seed = format!("{:?}{}{:?}", std::time::SystemTime::now(), std::process::id(), Instant::now());
        bytes.copy_from_slice(&Sha256::digest(seed.as_bytes()));
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// `code` and `state` from the browser's request line (`GET /callback?code=…`).
pub fn callback_params(request: &str) -> (Option<String>, Option<String>, Option<String>) {
    let target = request.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or_default();
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let mut out = (None, None, None);
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "code" => out.0 = Some(urldecode(v)),
            "state" => out.1 = Some(urldecode(v)),
            "error" => out.2 = Some(urldecode(v)),
            _ => {}
        }
    }
    out
}

fn token_from(answer: &Value, server: &str, token_endpoint: &str, client: &Client, resource: &str, old_refresh: Option<String>) -> Result<McpOAuthToken, String> {
    let access = answer["access_token"].as_str().ok_or_else(|| answer["error_description"].as_str().or(answer["error"].as_str()).unwrap_or("No token in the answer").to_owned())?;
    Ok(McpOAuthToken {
        server: server.to_owned(),
        access_token: access.to_owned(),
        refresh_token: answer["refresh_token"].as_str().map(String::from).or(old_refresh),
        expires_at: answer["expires_in"].as_u64().map_or(0, |s| now() + s),
        token_endpoint: token_endpoint.to_owned(),
        client_id: client.0.clone(),
        client_secret: client.1.clone(),
        resource: resource.to_owned(),
    })
}

/// (client id, secret) the token requests carry.
type Client = (String, Option<String>);

/// A token request's form, with the client secret when there is one.
fn with_secret<'a>(mut form: Vec<(&'a str, &'a str)>, secret: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    if let Some(s) = secret {
        form.push(("client_secret", s));
    }
    form
}

/// Signs in to `server` at `url` in the browser and keeps the token in
/// the vault under `vault_root`. Blocks until the browser comes back.
/// `manual`: the client from the server's config (secret resolved), else
/// one is registered on the fly.
pub fn sign_in(vault_root: &Path, server: &str, url: &str, manual: Option<&crate::mcp::OAuthClient>) -> Result<(), String> {
    let (authorize, token_endpoint, register) = endpoints(url, manual.and_then(|m| m.issuer.as_deref()))?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let redirect = format!("http://127.0.0.1:{}/callback", listener.local_addr().map_err(|e| e.to_string())?.port());
    let registered = || register.as_ref().and_then(|r| {
            http(
                "POST",
                r,
                Some(&json!({ "client_name": "Korupsi", "redirect_uris": [redirect], "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none" })),
                None,
            )
            .ok()
        })
        .and_then(|v| v["client_id"].as_str().map(String::from));
    let client: Client = match manual {
        Some(m) => (m.client_id.clone(), m.client_secret.clone()),
        None => (registered().ok_or("The server doesn't let apps register to sign in (no dynamic client registration). Set its client in the server's config: \"oauth\": { \"clientId\": …, \"clientSecret\": … }.")?, None),
    };
    let (verifier, state) = (random_token(), random_token());
    let link = format!(
        "{authorize}?response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}&resource={}",
        urlencode(&client.0),
        urlencode(&redirect),
        pkce_challenge(&verifier),
        state,
        urlencode(url)
    );
    korupsi_plugin_sdk::sys::open_url(&link);
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let code = loop {
        if started.elapsed() > SIGN_IN_WAIT {
            return Err("The sign-in didn't come back within 5 minutes.".into());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let (code, got_state, error) = callback_params(&String::from_utf8_lossy(&buf[..n]));
                let ok = code.is_some() && got_state.as_deref() == Some(state.as_str());
                let page = if ok { "Signed in. You can close this tab and go back to Korupsi." } else { "Sign-in failed. Go back to Korupsi and try again." };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<html><body style=\"font-family:system-ui;padding:3em\">{page}</body></html>");
                if let Some(e) = error {
                    return Err(format!("The server said: {e}"));
                }
                if ok {
                    break code.unwrap_or_default();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let answer = http(
        "POST",
        &token_endpoint,
        None,
        Some(&with_secret(vec![("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", &redirect), ("client_id", &client.0), ("code_verifier", &verifier), ("resource", url)], client.1.as_deref())),
    )?;
    save(vault_root, &token_from(&answer, server, &token_endpoint, &client, url, None)?)
}

/// A new access token for `token`, kept in the vault.
pub fn refresh(vault_root: &Path, token: &McpOAuthToken) -> Result<McpOAuthToken, String> {
    let refresh = token.refresh_token.clone().ok_or("No refresh token: sign in again.")?;
    let answer = http(
        "POST",
        &token.token_endpoint,
        None,
        Some(&with_secret(vec![("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", &token.client_id), ("resource", &token.resource)], token.client_secret.as_deref())),
    )?;
    let client: Client = (token.client_id.clone(), token.client_secret.clone());
    let fresh = token_from(&answer, &token.server, &token.token_endpoint, &client, &token.resource, Some(refresh))?;
    save(vault_root, &fresh)?;
    Ok(fresh)
}

/// The header a signed-in server gets, refreshed first when it's about to
/// run out; `None` when it isn't signed in.
pub fn bearer(vault_root: &Path, server: &str) -> Option<String> {
    let mut token = load(vault_root, server)?;
    if token.needs_refresh(now()) {
        token = refresh(vault_root, &token).unwrap_or(token);
    }
    Some(format!("Bearer {}", token.access_token))
}

/// Every minute, tokens about to run out are refreshed, so a chat
/// starting later doesn't wait for it.
pub fn refresh_in_background(vault_root: std::path::PathBuf, servers: impl Fn() -> Vec<String> + Send + 'static) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        for server in servers() {
            if let Some(token) = load(&vault_root, &server).filter(|t| t.needs_refresh(now())) {
                if let Err(e) = refresh(&vault_root, &token) {
                    eprintln!("makelar-code: refreshing {server}'s MCP sign-in: {e}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636 appendix B.
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_ne!(random_token(), random_token());
    }

    #[test]
    fn the_callback_is_read() {
        let (code, state, err) = callback_params("GET /callback?code=abc%2F1&state=xyz HTTP/1.1\r\nHost: x\r\n");
        assert_eq!((code.as_deref(), state.as_deref(), err), (Some("abc/1"), Some("xyz"), None));
        assert_eq!(callback_params("GET /callback?error=access_denied HTTP/1.1").2.as_deref(), Some("access_denied"));
        assert_eq!(origin("https://mcp.linear.app/sse?x=1").as_deref(), Some("https://mcp.linear.app"));
        assert_eq!(urlencode("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn tokens_refresh_near_their_end() {
        let t = |expires_at: u64, refresh: Option<&str>| McpOAuthToken {
            server: "s".into(),
            access_token: "a".into(),
            refresh_token: refresh.map(String::from),
            expires_at,
            token_endpoint: String::new(),
            client_id: String::new(),
            client_secret: Some("s3".into()),
            resource: String::new(),
        };
        assert!(!t(1_000, Some("r")).needs_refresh(600));
        assert!(t(1_000, Some("r")).needs_refresh(800));
        assert!(!t(1_000, None).needs_refresh(900));
        assert!(!t(0, Some("r")).needs_refresh(900), "no expiry said");
        let back = McpOAuthToken::from_json("s", &t(5, Some("r")).to_json()).unwrap();
        assert_eq!(back, t(5, Some("r")));
    }
}
