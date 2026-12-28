//! Unified Inbox (`Needs you` / `For your info` / `Done`), Simple/Advanced mode,
//! Usage Caps & Cost Insights, Secret Vault UI, Command Allowlist, Activity Log
//! (`decision-log.jsonl`), Team Map, Workspace Backup, Doctor/Sentinel health check,
//! and native desktop notifications (`Screen::Insights`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use chrono::Local;
use korupsi_plugin_sdk::view::*;
use serde::{Deserialize, Serialize};

use crate::state::AppState;
use crate::store::roster::BotRole;
use crate::store::{atomic_write, now_secs, Store};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InterfaceMode {
    #[default]
    Simple,
    Advanced,
}

impl InterfaceMode {
    pub fn is_advanced(self) -> bool {
        self == Self::Advanced
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRecord {
    pub id: String,
    pub timestamp_secs: u64,
    pub bot_id: String,
    pub kind: String,
    pub summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCaps {
    #[serde(default)]
    pub daily_usd: Option<f64>,
    #[serde(default)]
    pub monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLedger {
    /// `"YYYY-MM-DD"` -> total USD across all bots.
    #[serde(default)]
    pub daily_global: BTreeMap<String, f64>,
    /// `"YYYY-MM"` -> total USD across all bots.
    #[serde(default)]
    pub monthly_global: BTreeMap<String, f64>,
    /// `bot_id` -> (`"YYYY-MM-DD"` -> USD).
    #[serde(default)]
    pub daily_by_bot: BTreeMap<String, BTreeMap<String, f64>>,
    /// `bot_id` -> (`"YYYY-MM"` -> USD).
    #[serde(default)]
    pub monthly_by_bot: BTreeMap<String, BTreeMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentinelFinding {
    pub severity: &'static str,
    pub target: String,
    pub detail: String,
}

pub fn decision_log_path(store: &Store) -> PathBuf {
    store.root().join("decision-log.jsonl")
}

pub fn usage_ledger_path(store: &Store) -> PathBuf {
    store.root().join("usage-ledger.json")
}

pub fn append_activity(store: &Store, bot_id: &str, kind: &str, summary: &str) {
    let rec = ActivityRecord {
        id: crate::state::next_id("act"),
        timestamp_secs: now_secs(),
        bot_id: bot_id.to_string(),
        kind: kind.to_string(),
        summary: crate::store::vault::scrub_vault_secrets(store, bot_id, summary),
    };
    if let Ok(line) = serde_json::to_string(&rec) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(decision_log_path(store)) {
            let _ = writeln!(f, "{line}");
        }
    }
}

pub fn load_activity(store: &Store, limit: usize) -> Vec<ActivityRecord> {
    let Ok(f) = fs::File::open(decision_log_path(store)) else {
        return Vec::new();
    };
    let mut all: Vec<ActivityRecord> = BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect();
    all.reverse();
    all.truncate(limit);
    all
}

pub fn load_usage_ledger(store: &Store) -> UsageLedger {
    fs::read_to_string(usage_ledger_path(store))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn record_usage_spend(store: &Store, bot_id: &str, cost_usd: f64) {
    if cost_usd <= 0.0 {
        return;
    }
    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    let month = now.format("%Y-%m").to_string();
    let mut ledger = load_usage_ledger(store);
    *ledger.daily_global.entry(day.clone()).or_default() += cost_usd;
    *ledger.monthly_global.entry(month.clone()).or_default() += cost_usd;
    *ledger.daily_by_bot.entry(bot_id.to_string()).or_default().entry(day).or_default() += cost_usd;
    *ledger.monthly_by_bot.entry(bot_id.to_string()).or_default().entry(month).or_default() += cost_usd;
    if let Ok(json) = serde_json::to_string_pretty(&ledger) {
        let _ = store.with_lock(|| atomic_write(&usage_ledger_path(store), json.as_bytes()));
    }
}

/// Returns `Err(reason)` when either global or per-bot daily/monthly usage caps
/// have been reached.
pub fn check_usage_cap(
    store: &Store,
    bot_id: &str,
    bot_name: &str,
    global_caps: &UsageCaps,
    bot_caps: &UsageCaps,
) -> Result<(), String> {
    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    let month = now.format("%Y-%m").to_string();
    let ledger = load_usage_ledger(store);

    if let Some(cap) = global_caps.daily_usd.filter(|c| *c > 0.0) {
        let spent = ledger.daily_global.get(&day).copied().unwrap_or(0.0);
        if spent >= cap {
            return Err(format!(
                "Daily global spending cap (${cap:.2}) reached (${spent:.2} spent today). Raise or clear the cap in Insights & Safety."
            ));
        }
    }
    if let Some(cap) = global_caps.monthly_usd.filter(|c| *c > 0.0) {
        let spent = ledger.monthly_global.get(&month).copied().unwrap_or(0.0);
        if spent >= cap {
            return Err(format!(
                "Monthly global spending cap (${cap:.2}) reached (${spent:.2} spent this month). Raise or clear the cap in Insights & Safety."
            ));
        }
    }
    if let Some(cap) = bot_caps.daily_usd.filter(|c| *c > 0.0) {
        let spent = ledger.daily_by_bot.get(bot_id).and_then(|m| m.get(&day)).copied().unwrap_or(0.0);
        if spent >= cap {
            return Err(format!(
                "{bot_name}'s daily spending cap (${cap:.2}) reached (${spent:.2} spent today)."
            ));
        }
    }
    if let Some(cap) = bot_caps.monthly_usd.filter(|c| *c > 0.0) {
        let spent = ledger.monthly_by_bot.get(bot_id).and_then(|m| m.get(&month)).copied().unwrap_or(0.0);
        if spent >= cap {
            return Err(format!(
                "{bot_name}'s monthly spending cap (${cap:.2}) reached (${spent:.2} spent this month)."
            ));
        }
    }
    Ok(())
}

/// Doctor / Sentinel diagnostic pass: scans bot configs,
/// JSONL transcripts, working folders, and CLI engines for issues.
pub fn run_doctor_sentinel(state: &AppState) -> Vec<SentinelFinding> {
    let mut out = Vec::new();
    for (kind, ready, detail) in &state.engine_status {
        if !ready && state.bots.iter().any(|b| !b.archived && b.engine == *kind) {
            out.push(SentinelFinding {
                severity: "warning",
                target: kind.label().to_string(),
                detail: detail.clone(),
            });
        }
    }
    for bot in state.bots.iter().filter(|b| !b.archived) {
        if let Some(cwd) = &bot.cwd {
            if !cwd.trim().is_empty() && !Path::new(cwd).exists() {
                out.push(SentinelFinding {
                    severity: "warning",
                    target: bot.name.clone(),
                    detail: format!("Configured working folder `{cwd}` does not exist on disk."),
                });
            }
        }
        let tx_path = crate::store::transcript::transcript_path(&state.store, &bot.id);
        if let Ok(f) = fs::File::open(&tx_path) {
            let bad_lines = BufReader::new(f)
                .lines()
                .map_while(Result::ok)
                .filter(|l| !l.trim().is_empty() && serde_json::from_str::<serde_json::Value>(l).is_err())
                .count();
            if bad_lines > 0 {
                out.push(SentinelFinding {
                    severity: "error",
                    target: bot.name.clone(),
                    detail: format!("{bad_lines} corrupted JSONL line(s) detected in transcript.jsonl."),
                });
            }
        }
    }
    if out.is_empty() {
        out.push(SentinelFinding {
            severity: "ok",
            target: "Workspace".into(),
            detail: "All bot configs, transcripts, and active engines look healthy.".into(),
        });
    }
    out
}

/// Emits a non-blocking OS desktop notification for waiting questions, approvals, or failures.
/// Tells the person: kept in `notifications.jsonl` (what bots read with
/// `list_unread_notifications`), and shown on the desktop when `desktop`.
pub fn notify(store: &Store, bot_id: &str, kind: &str, title: &str, body: &str, desktop: bool) {
    let _ = crate::store::notifications::record(store, bot_id, kind, title, body);
    // The bot's own alert settings (Profile → Voice & Alerts) decide the desktop.
    let alerts = crate::store::roster::load_bot(store, bot_id).map(|b| b.alerts).unwrap_or_default();
    if alerts.desktop(kind, desktop) {
        notify_desktop(title, body);
    }
}

pub fn notify_desktop(title: &str, body: &str) {
    if cfg!(test) {
        return;
    }
    let clean_title = title.replace('"', "'").replace('\\', "");
    let clean_body: String = body.replace('"', "'").replace('\\', "").chars().take(160).collect();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let script = format!("display notification \"{clean_body}\" with title \"{clean_title}\"");
            let _ = std::process::Command::new("osascript").args(["-e", &script]).output();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("notify-send").args([&clean_title, &clean_body]).output();
        }
    });
}

pub fn render(state: &AppState) -> Node {
    let is_adv = state.config.interface_mode.is_advanced();
    let mode_label = if is_adv { "Advanced Mode" } else { "Simple Mode" };

    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Inbox, Insights & Vault", "shield.lefthalf.filled").font("headline"),
        spacer(),
        button(mode_label, "toggle_interface_mode")
            .icon(if is_adv { "slider.horizontal.3" } else { "sparkles" })
            .borderless()
            .help("Switch between Simple and Advanced interface modes (DESIGN.md §13)"),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections: Vec<Node> = Vec::new();

    // 1. Unified 3-Tab Inbox (`Needs you`, `For your info`, `Done`).
    let tab = state.inbox_tab.as_str();
    let tab_bar = hstack([
        button(
            &format!("Needs you ({})", state.pending_approvals.len() + state.credential_requests.iter().filter(|c| !c.fulfilled).count()),
            "set_inbox_tab:needs_you",
        )
        .checked(tab == "needs_you"),
        button(
            &format!(
                "For your info ({})",
                state.bots.iter().filter(|b| !b.archived && b.unread > 0).count() + crate::store::notifications::unread(&state.store, 99).len()
            ),
            "set_inbox_tab:fyi",
        )
        .checked(tab == "fyi"),
        button("Done", "set_inbox_tab:done").checked(tab == "done"),
        spacer(),
    ])
    .spacing(6.0);

    let mut inbox_rows: Vec<Node> = vec![tab_bar];
    match tab {
        "fyi" => {
            // What the person was told (approvals, automation reports, failures).
            let unread = crate::store::notifications::unread(&state.store, 20);
            if !unread.is_empty() {
                inbox_rows.push(
                    hstack([
                        text("Notifications").font("subheadline"),
                        spacer(),
                        button("Mark All Read", "mark_notifications_read").borderless(),
                    ])
                    .spacing(6.0),
                );
            }
            for n in unread {
                inbox_rows.push(
                    hstack([
                        text(&n.title).subtitle(&n.body).max_lines(2),
                        spacer(),
                        button("Open Chat", &format!("open_bot:{}", n.bot_id)).borderless(),
                    ])
                    .spacing(6.0),
                );
            }
            for b in state.bots.iter().filter(|b| !b.archived && b.unread > 0) {
                inbox_rows.push(
                    hstack([
                        text(&format!("{} ({}) — {}", b.name, b.unread, b.last_preview)).max_lines(1),
                        spacer(),
                        button("Open Chat", &format!("open_bot:{}", b.id)).prominent(),
                    ])
                    .spacing(6.0),
                );
            }
            if inbox_rows.len() == 1 {
                inbox_rows.push(text("No unread updates.").font("caption").foreground("secondary"));
            }
        }
        "done" => {
            for act in load_activity(&state.store, 10) {
                inbox_rows.push(
                    hstack([
                        text(&format!("[{}] {}", act.kind, act.summary)).font("caption").max_lines(1),
                        spacer(),
                        button("Open", &format!("open_bot:{}", act.bot_id)).borderless(),
                    ])
                    .spacing(6.0),
                );
            }
            if inbox_rows.len() == 1 {
                inbox_rows.push(text("No settled items yet.").font("caption").foreground("secondary"));
            }
        }
        _ => {
            for apr in &state.pending_approvals {
                let bname = state.bot(&apr.bot_id).map_or(apr.bot_id.as_str(), |b| b.name.as_str());
                inbox_rows.push(
                    hstack([
                        vstack([
                            text(&format!("{bname} · {}", apr.tool_name)).font("headline"),
                            text(&apr.summary).font("caption").foreground("secondary").max_lines(2),
                        ])
                        .spacing(2.0),
                        spacer(),
                        button("Allow", &format!("approve_allow:{}", apr.id)).prominent(),
                        button("Deny", &format!("approve_deny:{}", apr.id)).borderless(),
                        button("Jump", &format!("open_bot:{}", apr.bot_id)).borderless(),
                    ])
                    .spacing(6.0),
                );
            }
            for cred in state.credential_requests.iter().filter(|c| !c.fulfilled) {
                inbox_rows.push(
                    vstack([
                        label(
                            &format!("Credential Requested · `{}`", cred.secret_name),
                            "key.fill",
                        )
                        .font("headline")
                        .foreground("orange"),
                        text(&cred.description).font("caption").foreground("secondary"),
                        hstack([
                            text_field(&format!("cred_val_{}", cred.id), "Paste secret value (stored encrypted in vault.enc)…")
                                .secure(),
                            button("Save to Vault", &format!("fulfill_credential:{}", cred.id)).prominent(),
                        ])
                        .spacing(6.0),
                    ])
                    .padding(8.0)
                    .spacing(4.0)
                    .background("fill")
                    .corner_radius(8.0),
                );
            }
            if inbox_rows.len() == 1 {
                inbox_rows.push(text("Nothing waiting on you right now.").font("caption").foreground("secondary"));
            }
        }
    }
    sections.push(section("Unified Inbox", inbox_rows));

    // 2. Usage Caps & Cost Insights.
    let ledger = load_usage_ledger(&state.store);
    let now = Local::now();
    let today_str = now.format("%Y-%m-%d").to_string();
    let month_str = now.format("%Y-%m").to_string();
    let spent_today = ledger.daily_global.get(&today_str).copied().unwrap_or(0.0);
    let spent_month = ledger.monthly_global.get(&month_str).copied().unwrap_or(0.0);
    let total_tokens: u64 = state.bots.iter().map(|b| b.total_tokens).sum();

    let mut cost_rows: Vec<Node> = vec![
        text(&format!(
            "Today: ${spent_today:.4} · This month: ${spent_month:.4} · Cumulative tokens: {total_tokens}"
        ))
        .font("body"),
        text_field(
            "cap_daily_usd",
            "Global daily spending cap in USD (empty = unlimited)",
        )
        .value(state.config.usage_caps.daily_usd.map(|v| format!("{v:.2}")).unwrap_or_default().as_str()),
        text_field(
            "cap_monthly_usd",
            "Global monthly spending cap in USD (empty = unlimited)",
        )
        .value(state.config.usage_caps.monthly_usd.map(|v| format!("{v:.2}")).unwrap_or_default().as_str()),
        hstack([
            spacer(),
            button("Save Spending Caps", "save_usage_caps").icon("dollarsign.circle").prominent(),
        ]),
    ];
    for b in state.bots.iter().filter(|b| !b.archived && (b.total_cost_usd > 0.0 || b.total_tokens > 0)) {
        cost_rows.push(
            text(&format!("• {} — ${:.4} ({} tokens)", b.name, b.total_cost_usd, b.total_tokens))
                .font("caption")
                .foreground("secondary"),
        );
    }
    sections.push(section("Usage Caps & Cost Insights", cost_rows));

    // 3. Secret Vault (`vault.enc`).
    let primary_bot = state.primary_bot_id().unwrap_or_else(|| "chief-of-staff".into());
    let stored_secrets = crate::store::vault::list_secret_names(&state.store, &primary_bot);
    let mut vault_rows: Vec<Node> = vec![
        text("Secrets live encrypted in `bots/<id>/vault.enc` (0600) under an OS Keychain master key and are scrubbed from transcripts.")
            .font("caption")
            .foreground("secondary"),
        hstack([
            text_field("vault_new_name", "SECRET_NAME"),
            text_field("vault_new_val", "Secret value…").secure(),
            button("Store Secret", &format!("store_vault_secret:{primary_bot}")).icon("lock.fill").prominent(),
        ])
        .spacing(6.0),
    ];
    for (sname, _) in stored_secrets {
        vault_rows.push(
            hstack([
                label(&sname, "key.horizontal").font("monospaced"),
                spacer(),
                button("Remove", &format!("delete_vault_secret:{primary_bot}:{sname}"))
                    .icon("trash")
                    .borderless(),
            ])
            .spacing(6.0),
        );
    }
    sections.push(section("Secret Vault", vault_rows));

    // The safety floor shows in Simple too: it's what no approval level skips.
    let mut floor_rows: Vec<Node> = vec![text(
        "These shell commands are never approved by themselves, at any approval level, even when the command allowlist or Always Allow would: the bot always asks you first.",
    )
    .font("caption")
    .foreground("secondary")];
    floor_rows.extend(crate::harness::safety_floor::BUILTIN_RULES.iter().map(|r| text(&format!("• {r}")).font("caption")));
    floor_rows.push(
        text_field("safety_floor_box", "Your own rules: command prefixes, comma-separated (e.g. terraform destroy, kubectl delete)")
            .value(state.config.safety_floor_rules.join(", ").as_str()),
    );
    floor_rows.push(hstack([spacer(), button("Save Safety Floor", "save_safety_floor").prominent()]));
    sections.push(section("Safety Floor", floor_rows));

    // 4. Advanced: Command Allowlist, Team Map, Backup, Companion & Doctor/Sentinel.
    if is_adv {
        sections.push(section(
            "Command Allowlist",
            [
                text_field("cmd_allowlist_box", "Comma-separated shell prefixes always allowed (e.g. cargo test, git status)")
                    .value(state.config.command_allowlist.join(", ").as_str()),
                hstack([spacer(), button("Save Allowlist", "save_cmd_allowlist").prominent()]),
            ],
        ));

        let mut map_rows: Vec<Node> = Vec::new();
        for dept in state.departments() {
            let members: Vec<String> = state
                .bots
                .iter()
                .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(&dept))
                .map(|b| {
                    if b.role == BotRole::ChiefOfStaff {
                        format!("★ {}", b.name)
                    } else {
                        b.name.clone()
                    }
                })
                .collect();
            map_rows.push(text(&format!("{dept}: {}", members.join(" · "))).font("caption"));
        }
        sections.push(section("Team Map", map_rows));

        let findings = run_doctor_sentinel(state);
        let mut diag_rows: Vec<Node> = findings
            .into_iter()
            .map(|f| {
                let col = match f.severity {
                    "error" => "red",
                    "warning" => "orange",
                    _ => "green",
                };
                text(&format!("[{}] {}: {}", f.severity.to_uppercase(), f.target, f.detail))
                    .font("caption")
                    .foreground(col)
            })
            .collect();
        diag_rows.extend(sentinel_rows(state));
        diag_rows.push(
            hstack([
                button(
                    if state.config.bot_api_enabled { "Disable Local Bot API" } else { "Enable Local Bot API (127.0.0.1:8801)" },
                    "toggle_bot_api",
                )
                .borderless(),
                button(
                    if state.phone_pairing_code.is_some() { "Refresh Phone Pairing Code" } else { "Pair Korupsi Phone App" },
                    "pair_phone_companion",
                )
                .icon("iphone")
                .borderless(),
            ])
            .spacing(6.0),
        );
        if let Some(code) = &state.phone_pairing_code {
            diag_rows.push(
                text(&format!("Mobile Companion 6-digit pairing code: {code} (valid 10 minutes, works once)"))
                    .font("monospaced")
                    .foreground("accent"),
            );
            if let Some(uri) = &state.phone_pairing_uri {
                diag_rows.push(text(uri).font("caption").foreground("secondary").selectable());
            }
        }
        if state.config.bot_api_enabled {
            diag_rows.push(
                text("POST http://127.0.0.1:8801/v1/bots/<bot-id>/message with `Authorization: Bearer <key>` and `{\"prompt\": …}`.")
                    .font("caption")
                    .foreground("secondary"),
            );
            for b in state.bots.iter().filter(|b| !b.archived) {
                diag_rows.push(
                    hstack([
                        text(&format!("{} · {}", b.name, b.id)).font("caption"),
                        spacer(),
                        button("Copy Key", &format!("copy_bot_api_key:{}", b.id)).icon("doc.on.doc").borderless(),
                    ])
                    .spacing(6.0),
                );
            }
        }
        sections.push(section("Doctor / Sentinel & External Access", diag_rows));
        sections.push(section("Backup & Restore", backup_rows(state)));
    }

    vstack([header, divider(), scroll([form(sections)]).padding(10.0)]).spacing(0.0)
}

/// Back up everything to a folder, or replace everything from one.
fn backup_rows(state: &AppState) -> Vec<Node> {
    use crate::store::backup::format_bytes;
    let mut rows = vec![
        text("A copy of every bot: conversations, threads, memory, skills, groups, routines, settings and the bots' own files. Vault secrets, keychain keys and browser logins stay on this computer. Conversations aren't redacted, so keep backups private.")
            .font("caption")
            .foreground("secondary"),
        hstack([
            button("Back Up Now", "create_backup_now").icon("externaldrive.badge.checkmark"),
            button("Restore from Backup…", "choose_restore_backup").icon("clock.arrow.circlepath").borderless(),
            spacer(),
        ])
        .spacing(6.0),
    ];
    if let Some((dir, m)) = &state.pending_restore {
        let created = m.created.get(..16).unwrap_or(&m.created).replace('T', " ");
        let mut boxed = vec![
            text(&format!("Backup from {created} · Korupsi Bot {}", m.app_version)).font("headline"),
            text(&dir.display().to_string()).font("caption").foreground("secondary").selectable(),
            text(&format!(
                "{} bot(s) · {} group(s) · {} thread(s) · {} message(s) · {} file(s), {}",
                m.bots,
                m.groups,
                m.threads,
                m.messages,
                m.files,
                format_bytes(m.bytes)
            ))
            .font("caption"),
        ];
        for line in &m.not_included {
            boxed.push(text(&format!("Not included: {line}")).font("caption").foreground("secondary"));
        }
        boxed.push(
            text("This replaces every bot and conversation here; it doesn't merge. A safety copy of what's here now is kept in backups/ first. Routines arrive paused. Only restore backups you trust: instructions, skills and permissions come back too.")
                .font("caption")
                .foreground("orange"),
        );
        boxed.push(
            hstack([
                spacer(),
                button("Cancel", "cancel_restore_backup").borderless(),
                button("Replace with This Backup", "confirm_restore_backup").destructive(),
            ])
            .spacing(6.0),
        );
        rows.push(section("", boxed).destructive());
    }
    rows
}

/// The grouped failures of the last week, from the last Sentinel scan.
fn sentinel_rows(state: &AppState) -> Vec<Node> {
    use crate::store::sentinel::{Severity, MAX_ISSUES, WINDOW_SECS};
    let mut rows = Vec::new();
    let (at, issues) = match &state.sentinel_issues {
        Some((at, issues)) => (*at, issues.as_slice()),
        None => (0, &[][..]),
    };
    let ago = |secs: u64| {
        let d = crate::store::now_secs().saturating_sub(secs);
        match d {
            d if d < 120 => "just now".to_string(),
            d if d < 7_200 => format!("{} min ago", d / 60),
            d if d < 172_800 => format!("{} h ago", d / 3_600),
            d => format!("{} days ago", d / 86_400),
        }
    };
    let heading = if at == 0 {
        "Failures in the bots' conversations: not scanned yet.".to_string()
    } else if issues.is_empty() {
        format!("No failures in the bots' conversations in the last {} days (scanned {}).", WINDOW_SECS / 86_400, ago(at))
    } else {
        format!("{} kind(s) of failure in the last {} days (scanned {}):", issues.len(), WINDOW_SECS / 86_400, ago(at))
    };
    rows.push(
        hstack([text(&heading).font("caption"), spacer(), button("Scan Again", "sentinel_scan").icon("arrow.clockwise").borderless()])
            .spacing(6.0),
    );
    for i in issues.iter().take(MAX_ISSUES) {
        let what = match (&i.tool, i.kind) {
            (Some(t), _) => format!("{t} · {}", i.title),
            (None, "routine_failed") => format!("Routine {}", i.title),
            (None, _) => format!("Turn failed · {}", i.title),
        };
        let bots: Vec<&str> = i.bots.iter().map(String::as_str).collect();
        let line = format!("{what} ×{} · {} · last {}", i.count, bots.join(", "), ago(i.last_secs));
        let color = if i.severity == Severity::High { "red" } else { "orange" };
        rows.push(text(&line).font("caption").foreground(color).max_lines(2));
    }
    if issues.len() > MAX_ISSUES {
        rows.push(text(&format!("…and {} more.", issues.len() - MAX_ISSUES)).font("caption").foreground("secondary"));
    }
    rows
}

/// The team map for a host that doesn't draw it itself: each department's
/// bots, then who hands work to whom.
pub fn render_team_map(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Team Map", "person.3").font("headline"),
        spacer(),
    ])
    .padding(8.0)
    .spacing(6.0);
    let name_of = |id: &str| state.bot(id).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string());
    let mut sections: Vec<Node> = state
        .departments()
        .into_iter()
        .map(|dept| {
            let rows: Vec<Node> = state
                .bots
                .iter()
                .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(&dept))
                .map(|b| {
                    let star = if b.role == BotRole::ChiefOfStaff { "★ " } else { "" };
                    button(&format!("{star}{}", b.name), &format!("open_bot:{}", b.id)).borderless()
                })
                .collect();
            section(&dept, rows)
        })
        .collect();
    let edges: Vec<Node> = state
        .team_edges()
        .iter()
        .map(|e| text(&format!("{} → {} · {} · {}", name_of(&e.from), name_of(&e.to), e.state, e.reason)).font("caption").max_lines(1))
        .collect();
    if !edges.is_empty() {
        sections.push(section("Who hands work to whom", edges));
    }
    vstack([header, divider(), scroll([form(sections)]).padding(10.0)]).spacing(0.0)
}
