//! Automations: one page with three tabs.
//!
//! - **Webhooks** (E3/E4): hooks that start a task or a durable workflow,
//!   their settings (events, filter, dedupe key, coalesce window, GitHub
//!   signing secret, template), and the Deliveries log.
//! - **Workflows** (E5): the *Needs you* inbox first, then starting a
//!   durable run and every run with its progress, retries and output.
//! - **Worktree Cleanup** (D3): the rules and the report, "Delete now".
//!
//! Actions are `auto_…` (handled in `hub_actions.rs`).

use korupsi_plugin_sdk::view::*;

use agent_runtime::durable::{RunRecord, RunStatus};

use crate::state::State;
use crate::webhook_triggers::{Hook, Store as HookStore, Target};
use crate::worktree_cleanup::{Candidate, Rules};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Webhooks,
    Workflows,
    Cleanup,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Webhooks, Tab::Workflows, Tab::Cleanup];

    pub fn id(self) -> &'static str {
        match self {
            Tab::Webhooks => "webhooks",
            Tab::Workflows => "workflows",
            Tab::Cleanup => "cleanup",
        }
    }

    pub fn from_id(id: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.id() == id)
    }
}

#[derive(Debug, Default)]
pub struct AutoState {
    pub open: bool,
    pub tab: Tab,
    pub busy: Option<String>,
    pub message: Option<(String, bool)>,
    /// A new or rotated secret, shown once.
    pub banner: Option<String>,
    pub hooks: HookStore,
    /// Whether the receiver listens (its port), or why not; None: not started.
    pub server: Option<Result<u16, String>>,
    pub runs: Vec<RunRecord>,
    /// (name, description, version) of the workflows that can start.
    pub workflows: Vec<(String, String, u32)>,
    pub max_concurrent: usize,
    pub rules: Rules,
    pub report: Vec<Candidate>,
    pub report_loaded: bool,
}

fn card(children: Vec<Node>) -> Node {
    vstack(children).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading")
}

fn chip(label_text: &str, action: &str, on: bool) -> Node {
    let b = button(label_text, action).chip();
    if on {
        b.prominent()
    } else {
        b
    }
}

fn ago(at: u64) -> String {
    let now = agent_runtime::durable::now_secs();
    let d = now.saturating_sub(at);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86_400),
    }
}

pub fn view(s: &State) -> Node {
    let a = &s.automation;
    let inbox = agent_runtime::durable::needs_you(&a.runs);
    let head = hstack([
        button("Done", "auto_close").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Automations", "bolt.horizontal").font("headline"),
        spacer(),
        button("Refresh", "auto_refresh").icon("arrow.clockwise").borderless(),
    ])
    .spacing(8.0)
    .padding(8.0);
    let workflows = if inbox > 0 { format!("Workflows · {inbox} need you") } else { "Workflows".to_string() };
    let tabs = hstack([
        chip("Webhooks", "auto_tab:webhooks", a.tab == Tab::Webhooks).icon("antenna.radiowaves.left.and.right"),
        chip(&workflows, "auto_tab:workflows", a.tab == Tab::Workflows).icon(if inbox > 0 { "exclamationmark.circle.fill" } else { "flowchart" }),
        chip("Worktree Cleanup", "auto_tab:cleanup", a.tab == Tab::Cleanup).icon("trash"),
        spacer(),
    ])
    .spacing(4.0)
    .padding(6.0);
    let mut rows = Vec::new();
    if let Some(what) = &a.busy {
        rows.push(hstack([progress(None).width(60.0), text(what).font("caption").foreground("secondary")]).spacing(8.0));
    }
    rows.extend(crate::view::outcome_line(&a.message));
    rows.extend(match a.tab {
        Tab::Webhooks => webhooks(a),
        Tab::Workflows => runs(a),
        Tab::Cleanup => cleanup(a),
    });
    vstack([head, tabs, divider(), scroll(rows).spacing(8.0).padding(12.0)]).spacing(0.0)
}

// ── Webhooks (E3/E4) ────────────────────────────────────────────────────

fn target_line(h: &Hook) -> String {
    match &h.target {
        Target::Prompt(_) => format!("Starts a task with {} in {}", if h.engine.is_empty() { "the default engine" } else { &h.engine }, if h.workspace.is_empty() { "the workspace" } else { &h.workspace }),
        Target::Workflow { name, .. } => format!("Starts a durable run of workflow “{name}”"),
    }
}

fn webhooks(a: &AutoState) -> Vec<Node> {
    let mut rows = vec![match &a.server {
        None => label("The receiver starts with the panel.", "antenna.radiowaves.left.and.right").font("caption").foreground("secondary"),
        Some(Ok(port)) => label(&format!("Listening on http://127.0.0.1:{port}/hooks/… (this Mac only)"), "dot.radiowaves.left.and.right").font("caption").foreground("secondary"),
        Some(Err(e)) => label(&format!("The receiver isn't running: {e}"), "exclamationmark.triangle.fill").font("caption").foreground("red"),
    }];
    if let Some(banner) = &a.banner {
        rows.push(card(vec![
            label("Copy this now: the secret isn't shown again.", "key.fill").font("headline"),
            code(banner).copyable(),
            hstack([spacer(), button("Done", "auto_banner_dismiss")]),
        ]));
    }
    let workflow_names: Vec<Node> = a.workflows.iter().map(|(name, _, _)| text(name).font("caption").foreground("secondary")).collect();
    rows.push(disclosure(
        "New Webhook",
        [
            text_field("auto_hook_name", "Name, e.g. New GitHub PR"),
            text_field("auto_hook_workflow", "Workflow to run (empty: a task in a new tab)"),
            text_field("auto_hook_template", "Prompt or workflow input: Review PR #{{body.number}}: {{body.pull_request.title}}").multiline(4),
            text("Placeholders: {{event}}, {{body.path.to.field}}, {{header.x-name}}, {{body}}. Their values are treated as untrusted data.").font("caption").foreground("secondary"),
            hstack([spacer(), button("Create Webhook", "auto_hook_create").prominent()]),
        ]
        .into_iter()
        .chain(if workflow_names.is_empty() { Vec::new() } else { vec![text("Workflows:").font("caption")] })
        .chain(workflow_names),
    ));
    if a.hooks.hooks.is_empty() {
        rows.push(empty_state("No Webhooks", "antenna.radiowaves.left.and.right", "A webhook starts a task or a workflow when GitHub, CI or any service posts to it."));
    }
    for h in &a.hooks.hooks {
        let id = &h.id;
        let template = match &h.target {
            Target::Prompt(t) => t.clone(),
            Target::Workflow { input, .. } => input.clone(),
        };
        rows.push(card(vec![
            hstack([
                image(if h.enabled { "bolt.fill" } else { "bolt.slash" }).foreground(if h.enabled { "accent" } else { "secondary" }),
                vstack([text(&h.name).font("headline"), text(&format!("{} · {id}", target_line(h))).font("caption").foreground("secondary")]).spacing(2.0).align("leading"),
                spacer(),
                button(if h.enabled { "Pause" } else { "Resume" }, &format!("auto_hook_toggle:{id}")).borderless(),
                menu(
                    "",
                    [
                        button("Rotate Secret", &format!("auto_hook_rotate:{id}")).icon("key"),
                        divider(),
                        button("Delete Webhook", &format!("auto_hook_delete:{id}")).icon("trash").destructive(),
                    ],
                )
                .icon("ellipsis.circle")
                .chip(),
            ])
            .spacing(8.0),
            disclosure(
                "Settings",
                [
                    text_field(&format!("auto_events_{id}"), "GitHub events, e.g. pull_request, issues (empty: all)").value(h.events.join(", ")).labeled("Events", ""),
                    text_field(&format!("auto_filter_{id}"), "action=opened|reopened; pull_request.draft!=true").value(h.filter.clone()).labeled("Filter", ""),
                    text_field(&format!("auto_dedupe_{id}"), crate::webhook_triggers::DEFAULT_DEDUPE).value(h.dedupe.clone()).labeled("Dedupe key", ""),
                    text_field(&format!("auto_coalesce_{id}"), "0").value(h.coalesce_secs.to_string()).labeled("Coalesce (seconds)", ""),
                    text_field(&format!("auto_ghsecret_{id}"), if h.github_hmac { "Saved — type to replace, “-” to turn off" } else { "GitHub webhook secret (checks X-Hub-Signature-256)" })
                        .secure()
                        .labeled("GitHub signing", ""),
                    text_field(&format!("auto_template_{id}"), "Template").value(template).multiline(4).labeled("Template", ""),
                    hstack([spacer(), button("Save", &format!("auto_hook_save:{id}")).prominent()]),
                ],
            ),
        ]));
    }
    rows.push(hstack([text("Deliveries").font("headline"), spacer(), button("Clear Log", "auto_deliveries_clear").borderless().disabled(a.hooks.deliveries.is_empty())]));
    if a.hooks.deliveries.is_empty() {
        rows.push(text("Nothing delivered yet.").font("caption").foreground("secondary"));
    }
    for d in a.hooks.deliveries.iter().take(40) {
        let name = a.hooks.hook(&d.hook_id).map(|h| h.name.as_str()).unwrap_or(d.hook_id.as_str());
        let color = match d.status.as_str() {
            "dispatched" | "accepted" | "coalesced" => "green",
            "failed" | "unauthorized" => "red",
            _ => "secondary",
        };
        let mut line = format!("{name} · {}", if d.event.is_empty() { "—" } else { &d.event });
        if !d.detail.is_empty() {
            line.push_str(&format!(" · {}", d.detail));
        }
        rows.push(
            hstack([
                text(&d.status).font("caption").foreground(color).width(80.0),
                text(&line).font("caption").max_lines(2),
                spacer(),
                text(&ago(d.at)).font("caption").foreground("secondary"),
            ])
            .spacing(6.0),
        );
    }
    rows
}

// ── Workflows (E5) ──────────────────────────────────────────────────────

fn status_icon(status: RunStatus) -> (&'static str, &'static str) {
    match status {
        RunStatus::Done => ("checkmark.circle.fill", "green"),
        RunStatus::Failed => ("xmark.circle.fill", "red"),
        RunStatus::Cancelled => ("stop.circle", "secondary"),
        RunStatus::NeedsYou => ("exclamationmark.circle.fill", "orange"),
        RunStatus::Retrying => ("arrow.clockwise.circle", "orange"),
        RunStatus::Running => ("circle.dotted", "accent"),
        RunStatus::Queued => ("clock", "secondary"),
    }
}

fn runs(a: &AutoState) -> Vec<Node> {
    let mut rows = Vec::new();
    let waiting: Vec<&RunRecord> = a.runs.iter().filter(|r| r.status == RunStatus::NeedsYou).collect();
    if !waiting.is_empty() {
        rows.push(label("Needs You", "tray.and.arrow.down.fill").font("headline").foreground("orange"));
    }
    for r in waiting {
        let Some(ask) = &r.ask else { continue };
        let mut parts = vec![
            text(&format!("{} · {}", r.spec.name, ask.title)).font("headline"),
            markdown(&ask.question),
        ];
        if ask.approval {
            parts.push(hstack([
                spacer(),
                button("Reject", &format!("auto_run_answer:{}:reject", r.id)).destructive(),
                button("Approve", &format!("auto_run_answer:{}:approve", r.id)).prominent(),
            ]).spacing(6.0));
        } else {
            parts.push(text_field(&format!("auto_answer_{}", r.id), "Your answer").multiline(4));
            parts.push(hstack([spacer(), button("Send Answer", &format!("auto_run_answer:{}", r.id)).prominent()]));
        }
        rows.push(card(parts));
    }
    let max_items: Vec<Node> = (1..=4).map(|n| button(&format!("{n} at once"), &format!("auto_wf_max:{n}")).checked(n == a.max_concurrent)).collect();
    rows.push(hstack([text("Start a Durable Run").font("headline"), spacer(), menu(&format!("{} at once", a.max_concurrent.max(1)), max_items).icon("square.stack").chip()]));
    rows.push(text("Steps are saved as they finish, so a run survives a restart; asks wait in Needs You; a failed step is retried after 5, 20 and 80 minutes.").font("caption").foreground("secondary"));
    rows.push(text_field("auto_wf_input", "Input for the workflow ({{input}})").multiline(3));
    for (name, description, version) in &a.workflows {
        rows.push(
            hstack([
                vstack([text(&format!("{name}  v{version}")).font("subheadline"), text(description).font("caption").foreground("secondary").max_lines(2)]).spacing(2.0).align("leading"),
                spacer(),
                button("Run", &format!("auto_wf_start:{name}")).icon("play.fill"),
            ])
            .spacing(6.0),
        );
    }
    rows.push(divider());
    rows.push(text("Runs").font("headline"));
    if a.runs.is_empty() {
        rows.push(text("No runs yet.").font("caption").foreground("secondary"));
    }
    for r in &a.runs {
        let (icon, color) = status_icon(r.status);
        let (done, all) = r.progress();
        let mut status = format!("{} · {done}/{all} steps · v{} · {} · {}", r.status.label(), r.spec.version, if r.trigger.is_empty() { "manual" } else { &r.trigger }, ago(r.created_at));
        if r.status == RunStatus::Retrying {
            status.push_str(&format!(" · try {} {}", r.attempts + 1, if r.retry_at > agent_runtime::durable::now_secs() { format!("in {} min", (r.retry_at - agent_runtime::durable::now_secs()).div_ceil(60)) } else { "soon".into() }));
        }
        if let Some(current) = r.current.as_deref().filter(|_| !r.status.finished()) {
            status.push_str(&format!(" · {current}"));
        }
        if let Some(spec) = a.workflows.iter().find(|w| w.0 == r.spec.name) {
            if spec.2 != r.spec.version {
                status.push_str(&format!(" · v{} available", spec.2));
            }
        }
        let mut actions = vec![image(icon).foreground(color), vstack([text(&r.spec.name).font("headline"), text(&status).font("caption").foreground("secondary").max_lines(2)]).spacing(2.0).align("leading"), spacer()];
        if !r.status.finished() {
            actions.push(button("Cancel", &format!("auto_run_cancel:{}", r.id)).icon("stop.circle").borderless());
        }
        if matches!(r.status, RunStatus::Failed | RunStatus::Cancelled | RunStatus::Retrying) {
            actions.push(button("Retry Now", &format!("auto_run_retry:{}", r.id)).icon("arrow.clockwise").borderless());
        }
        if r.status.finished() {
            actions.push(button("Delete", &format!("auto_run_delete:{}", r.id)).icon("trash").icon_only().borderless());
        }
        let mut parts = vec![hstack(actions).spacing(8.0).top_aligned()];
        if let Some(e) = &r.error {
            parts.push(text(e).font("caption").foreground("red").max_lines(4));
        }
        if !r.final_output.is_empty() {
            parts.push(disclosure("Output", [markdown(&r.final_output)]));
        } else if !r.outputs.is_empty() {
            parts.push(disclosure(&format!("Saved steps ({})", r.outputs.len()), r.outputs.iter().map(|(k, v)| vstack([text(k).font("caption").foreground("secondary"), markdown(v)]).spacing(2.0).align("leading"))));
        }
        rows.push(card(parts));
    }
    rows
}

// ── Worktree cleanup (D3) ───────────────────────────────────────────────

fn cleanup(a: &AutoState) -> Vec<Node> {
    let r = &a.rules;
    let idle: Vec<Node> = [0u64, 7, 14, 30, 60]
        .into_iter()
        .map(|d| button(&if d == 0 { "Never".to_string() } else { format!("{d} days") }, &format!("auto_cleanup_idle:{d}")).checked(d == r.idle_days))
        .collect();
    let mut rows = vec![
        text("Worktrees whose work is merged, whose PR is merged, or that sat idle are done with. One that still holds work — uncommitted files, commits pushed nowhere, an open tab — is always kept.")
            .font("caption")
            .foreground("secondary"),
        hstack([
            chip(if r.auto { "Delete Automatically: On" } else { "Delete Automatically: Off" }, "auto_cleanup_auto", r.auto).icon("clock.arrow.circlepath"),
            chip(if r.pr_merged { "When PR Merged: On" } else { "When PR Merged: Off" }, "auto_cleanup_pr", r.pr_merged).icon("arrow.triangle.merge"),
            menu(&format!("Idle: {}", if r.idle_days == 0 { "never".to_string() } else { format!("{} days", r.idle_days) }), idle).icon("moon.zzz").chip(),
            spacer(),
        ])
        .spacing(4.0),
    ];
    let deletable = a.report.iter().filter(|c| c.deletable()).count();
    rows.push(hstack([
        button("Check Now", "auto_cleanup_scan").icon("magnifyingglass").disabled(a.busy.is_some()),
        spacer(),
        button(&format!("Delete {deletable} Now"), "auto_cleanup_delete").destructive().prominent().disabled(deletable == 0 || a.busy.is_some()),
    ]));
    if a.report.is_empty() {
        rows.push(empty_state(if a.report_loaded { "No Worktrees" } else { "Worktree Cleanup" }, "folder.badge.minus", if a.report_loaded { "This workspace has no worktrees." } else { "Check now to see which worktrees are done with." }));
    }
    for c in &a.report {
        let f = &c.facts;
        let (icon, color, why) = match (&c.reason, &c.keep) {
            (Some(reason), None) => ("trash", "red", format!("Done: {reason}")),
            (Some(reason), Some(keep)) => ("lock.fill", "orange", format!("Done ({reason}) but kept: {keep}")),
            (None, _) => ("hammer", "secondary", format!("In use{}", if f.idle_days > 0 { format!(" · idle {} days", f.idle_days) } else { String::new() })),
        };
        rows.push(card(vec![hstack([
            image(icon).foreground(color),
            vstack([text(&f.name).font("headline"), text(&format!("{} · {why}", f.branch.as_deref().unwrap_or("detached"))).font("caption").foreground("secondary").max_lines(2)]).spacing(2.0).align("leading"),
            spacer(),
            button("Reveal", &format!("reveal:{}", f.dir)).icon("folder").icon_only().borderless(),
        ])
        .spacing(8.0)]));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tab_renders_its_actions() {
        let mut s = State::new();
        s.automation.open = true;
        s.automation.server = Some(Ok(8802));
        let (hook, _) = crate::webhook_triggers::new_hook("PRs", Target::Prompt("x".into()), "/ws", "claude", 1);
        let id = hook.id.clone();
        s.automation.hooks.hooks.push(hook);
        let json = view(&s).to_json().to_string();
        assert!(json.contains(&format!("auto_hook_save:{id}")) && json.contains("auto_hook_create"), "{json}");

        s.automation.tab = Tab::Workflows;
        let spec = agent_runtime::workflow::builtin_workflows().remove(1);
        let mut run = RunRecord::new(spec, "in", "manual", "/ws");
        run.status = RunStatus::NeedsYou;
        run.ask = Some(agent_runtime::durable::PendingAsk { step: "approve-plan".into(), title: "Approve".into(), question: "OK?".into(), approval: true });
        s.automation.runs.push(run.clone());
        let json = view(&s).to_json().to_string();
        assert!(json.contains(&format!("auto_run_answer:{}:approve", run.id)) && json.contains("need you"), "{json}");

        s.automation.tab = Tab::Cleanup;
        s.automation.report = vec![crate::worktree_cleanup::judge(crate::worktree_cleanup::Facts { name: "a".into(), merged: true, ..Default::default() }, &Rules::default())];
        assert!(view(&s).to_json().to_string().contains("Delete 1 Now"));
    }
}
