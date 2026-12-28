//! External MCP Servers screen (`Screen::McpServers`): one-box paste, automatic
//! handshake verification, write-only secrets, and retry/fix-keys actions.

use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::mcp_servers::{ExternalMcpServer, McpTransport};

pub fn render(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("MCP Servers", "puzzlepiece.extension").font("headline"),
        spacer(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let add_section = section(
        "Add MCP Server",
        [
            text_field("mcp_new_name", "Optional display name (leave blank to infer automatically)"),
            text_field(
                "mcp_paste_box",
                "Paste a URL, `claude mcp add …`, `npx`/`uvx`/`docker run` command, or `mcpServers` JSON…",
            )
            .multiline(4),
            hstack([
                spacer(),
                button("Add & Test Server", "add_mcp_server").icon("plus").prominent(),
            ]),
        ],
    )
    .footer("Secrets and headers are stored write-only in your OS Keychain. Placeholders like $TOKEN or YOUR_API_KEY prompt you below instead of saving literally.");

    let rows: Vec<Node> = state.mcp_servers.iter().map(server_card).collect();
    let list_section = if rows.is_empty() {
        section(
            "Configured Servers (0)",
            [text("No custom MCP servers added yet. Bots set to use all enabled MCP servers get new connections automatically on their next turn.")
                .font("caption")
                .foreground("secondary")],
        )
    } else {
        section(&format!("Configured Servers ({})", rows.len()), rows)
    };

    vstack([header, divider(), scroll([form([add_section, list_section])]).padding(8.0)]).spacing(0.0)
}

fn server_card(s: &ExternalMcpServer) -> Node {
    let endpoint = match &s.transport {
        McpTransport::Stdio { command, args } => {
            if args.is_empty() {
                format!("Command · {command}")
            } else {
                format!("Command · {command} {}", args.join(" "))
            }
        }
        McpTransport::Http { url, sse } => format!("{} · {url}", if *sse { "SSE" } else { "Streamable HTTP" }),
    };

    let (status_line, status_color) = if !s.missing_secrets.is_empty() {
        (
            format!("Saved, off — enter secret value(s) for: {}", s.missing_secrets.join(", ")),
            "orange",
        )
    } else if s.enabled {
        (format!("Connected: {} tools", s.last_tool_count), "green")
    } else if let Some(err) = &s.last_error {
        (format!("Saved, but off: {err}"), "red")
    } else if s.last_test_ok == Some(true) {
        (format!("Off (last test passed: {} tools)", s.last_tool_count), "secondary")
    } else {
        ("Off (not tested yet)".to_string(), "secondary")
    };

    let mut rows = vec![
        hstack([
            text(&s.name).font("headline"),
            spacer(),
            toggle(&format!("mcp_on_{}", s.id), if s.enabled { "On" } else { "Off" })
                .value(s.enabled)
                .on_change(&format!("toggle_mcp_server:{}", s.id)),
            button("Test", &format!("test_mcp_server:{}", s.id)).icon("arrow.clockwise").borderless(),
            button("Delete", &format!("delete_mcp_server:{}", s.id)).icon("trash").icon_only().borderless(),
        ])
        .spacing(6.0),
        text(&endpoint).font("caption").foreground("secondary").max_lines(2),
        text(&status_line).font("caption").foreground(status_color),
    ];

    let all_keys: Vec<(&str, &String)> = s
        .env_keys
        .iter()
        .map(|k| ("env", k))
        .chain(s.header_keys.iter().map(|k| ("hdr", k)))
        .collect();
    if !all_keys.is_empty() {
        let mut secret_rows: Vec<Node> = all_keys
            .iter()
            .map(|(kind, k)| {
                let missing = s.missing_secrets.iter().any(|m| m == *k);
                let hint = if missing {
                    format!("{k} — value needed")
                } else {
                    format!("{k} — configured (leave blank to keep)")
                };
                text_field(&format!("mcp_sec_{}_{kind}_{k}", s.id), &hint)
            })
            .collect();
        secret_rows.push(hstack([
            spacer(),
            button("Save Keys & Retest", &format!("save_mcp_secrets:{}", s.id)).prominent(),
        ]));
        let disc = disclosure("Keys & Headers (write-only)", secret_rows).id(format!("mcp-keys-{}", s.id));
        rows.push(if !s.missing_secrets.is_empty() || s.last_error.is_some() { disc.expanded() } else { disc });
    }

    vstack(rows)
        .id(format!("mcp-card-{}", s.id))
        .padding(8.0)
        .spacing(4.0)
        .background("fill")
        .bordered()
        .corner_radius(8.0)
}
