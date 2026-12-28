//! The Customize screen: one section at a time (plugins, skills, hooks,
//! memory, agents, output style), picked at the top.

use korupsi_plugin_sdk::view::*;

use crate::agent::kind::EngineKind;
use crate::customize::{self, HOOK_SOURCES, PLUGIN_SCOPES, SECTIONS, SKILL_STATES};
use crate::state::State;
use crate::view::{first_sentence, outcome_line};

/// Cross-engine Customize sections shown for non-Claude engines.
pub const UNIFIED_SECTIONS: &[(&str, &str)] = &[
    ("skills", "Skills"),
    ("rules", "Rules"),
    ("hooks", "Hooks"),
    ("memory", "Memory"),
    ("sandbox", "Sandbox"),
];

/// Plugins found by a search, at most.
const PLUGIN_RESULTS: usize = 20;

pub fn customize_view(s: &State) -> Node {
    let loading = s.customize_pending > 0 || s.plugins_loading;
    let is_claude = s.engine == EngineKind::Claude;
    let mut head = vec![
        button("Done", "toggle_customize").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label(if is_claude { "Customize" } else { "Customize (Cross-Engine)" }, "puzzlepiece.extension").font("headline"),
        spacer(),
    ];
    if loading {
        head.push(progress(None));
    }
    head.push(
        button("Refresh", "customize_refresh")
            .icon("arrow.clockwise")
            .icon_only()
            .borderless()
            .help("Read everything again")
            .disabled(loading),
    );
    let sections = if is_claude { SECTIONS } else { UNIFIED_SECTIONS };
    let active_section = if is_claude {
        s.customize_section.as_str()
    } else if UNIFIED_SECTIONS.iter().any(|(id, _)| *id == s.customize_section) {
        s.customize_section.as_str()
    } else {
        "skills"
    };
    let picker_row = picker("customize_section", "", sections).picker_style("segmented").on_change("customize_section");
    let mut content = vec![picker_row];
    content.extend(outcome_line(&s.customize_message));
    if is_claude {
        content.extend(match active_section {
            "skills" => skills(s),
            "hooks" => hooks(s),
            "memory" => memory(s),
            "agents" => agents(s),
            "styles" => styles(s),
            _ => plugins(s),
        });
    } else {
        content.extend(match active_section {
            "rules" => unified_rules(s),
            "hooks" => unified_hooks(s),
            "memory" => unified_memory(s),
            "sandbox" => unified_sandbox(s),
            _ => unified_skills(s),
        });
    }
    vstack([hstack(head).spacing(8.0).padding(8.0), divider(), scroll(content).spacing(12.0).padding(12.0)]).spacing(0.0)
}

fn unified_skills(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Progressive disclosure skills from .korupsi/skills, .agents/skills, and .claude/skills. Toggle without editing source files.")];
    if s.custom_index.skills.is_empty() {
        nodes.push(caption("No workspace or global skills found."));
        return nodes;
    }
    for sk in &s.custom_index.skills {
        let toggle_label = if sk.enabled { "Disable" } else { "Enable" };
        nodes.push(card([hstack([
            vstack([
                hstack([text(&sk.name).font("headline"), caption(&sk.scope)]).spacing(6.0),
                text(first_sentence(&sk.description)).font("caption").max_lines(2),
            ])
            .spacing(2.0)
            .align("leading"),
            spacer(),
            button(toggle_label, &format!("ext_toggle_skill:{}", sk.name)),
        ])
        .spacing(8.0)]));
    }
    nodes
}

fn unified_rules(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Always-on and glob-triggered rules from .korupsi/rules, .agents/rules, and .claude/rules.")];
    if s.custom_index.rules.is_empty() {
        nodes.push(caption("No rules found."));
        return nodes;
    }
    for rule in &s.custom_index.rules {
        let meta = if rule.globs.is_empty() {
            format!("{} · always on", rule.scope)
        } else {
            format!("{} · globs: {}", rule.scope, rule.globs.join(", "))
        };
        let toggle_label = if rule.enabled { "Disable" } else { "Enable" };
        nodes.push(card([hstack([
            vstack([
                text(&rule.name).font("headline"),
                caption(&meta),
            ])
            .spacing(2.0)
            .align("leading"),
            spacer(),
            button(toggle_label, &format!("ext_toggle_rule:{}", rule.name)),
        ])
        .spacing(8.0)]));
    }
    nodes
}

fn unified_hooks(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Cross-engine lifecycle hooks from ~/.korupsi/hooks.json, .korupsi/hooks.json, .agents/hooks.json, and .claude/settings*.json.")];
    if s.cross_hooks.entries.is_empty() {
        nodes.push(caption("No hooks configured. Add entries to .korupsi/hooks.json or .agents/hooks.json."));
        return nodes;
    }
    for h in &s.cross_hooks.entries {
        let matcher = h.matcher.as_deref().unwrap_or("*");
        nodes.push(card([vstack([
            hstack([text(h.event.as_str()).font("headline"), caption(&format!("{matcher} · {}", h.source))]).spacing(6.0),
            text(&h.command).font("caption"),
        ])
        .spacing(2.0)
        .align("leading")]));
    }
    nodes
}

fn unified_memory(s: &State) -> Vec<Node> {
    let user_ok = !crate::memory::load_user_memory().is_empty();
    let proj_ok = s.workspace.as_deref().is_some_and(|w| !crate::memory::load_project_memory(std::path::Path::new(w)).is_empty());
    vec![
        caption("Cross-engine memory shared across all engines. Agents can also update it via memory_save / memory_search."),
        card([hstack([
            vstack([text("User Memory (~/.korupsi/memory/user.md)").font("headline"), caption(if user_ok { "Configured" } else { "Empty" })]).align("leading"),
            spacer(),
            button("Edit…", "memory_open_user"),
        ])]),
        card([hstack([
            vstack([text("Project Memory (.korupsi/memory/project.md)").font("headline"), caption(if proj_ok { "Configured" } else { "Empty" })]).align("leading"),
            spacer(),
            button("Edit…", "memory_open_project"),
        ])]),
    ]
}

fn unified_sandbox(s: &State) -> Vec<Node> {
    let pol = &s.sandbox_policy;
    vec![
        caption("OS-level terminal sandbox (macOS Seatbelt / Linux bwrap) and network policy for Direct API & Makelar tools."),
        card([vstack([
            text(&format!("Sandbox Mode: {}", pol.mode.as_str())).font("headline"),
            hstack([
                button("Off", "sandbox_policy_mode:off").checked(pol.mode.as_str() == "off"),
                button("Workspace Write", "sandbox_policy_mode:workspace-write").checked(pol.mode.as_str() == "workspace-write"),
                button("Read Only", "sandbox_policy_mode:read-only").checked(pol.mode.as_str() == "read-only"),
            ])
            .spacing(6.0),
        ])
        .spacing(6.0)
        .align("leading")]),
        card([vstack([
            text(&format!("Network Access: {}", pol.allow_network.as_str())).font("headline"),
            hstack([
                button("Allow", "sandbox_policy_net:allow").checked(pol.allow_network.as_str() == "allow"),
                button("Ask", "sandbox_policy_net:ask").checked(pol.allow_network.as_str() == "ask"),
                button("Deny", "sandbox_policy_net:deny").checked(pol.allow_network.as_str() == "deny"),
            ])
            .spacing(6.0),
        ])
        .spacing(6.0)
        .align("leading")]),
        {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let installed = makelar_daemon::service::is_service_installed(&home);
            card([vstack([
                text("Headless Background Daemon & Remote Control").font("headline"),
                caption(if installed {
                    "OS background service (launchd / systemd) is installed. Cron schedules and re-attachable sessions stay alive when Korupsi closes."
                } else {
                    "Install makelar-daemon as an OS background service to keep sessions, schedules, ACP/Web UI, and Phone Control running 24/7."
                }),
                hstack([
                    if installed {
                        button("Uninstall Service", "daemon_service_uninstall")
                    } else {
                        button("Install Background Service", "daemon_service_install").prominent()
                    },
                    button("Check Daemon Status", "daemon_status"),
                    button("Share Redacted HTML", "share_transcript_html"),
                ])
                .spacing(6.0),
            ])
            .spacing(6.0)
            .align("leading")])
        },
    ]
}

fn caption(t: &str) -> Node {
    text(t).font("caption").foreground("secondary")
}

fn waiting(what: &str) -> Node {
    hstack([progress(None), caption(&format!("Reading {what}…"))]).spacing(6.0)
}

fn card(children: impl IntoIterator<Item = Node>) -> Node {
    vstack(children).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading")
}

// ── Plugins ──────────────────────────────────────────────────────────────

fn plugins(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Plugins add skills, agents, hooks and MCP servers. Changes apply to new messages.")];
    let Some(plugins) = &s.plugins else {
        nodes.push(if s.plugins_loading { waiting("plugins") } else { caption("Claude Code lists plugins once it's found.") });
        return nodes;
    };
    nodes.push(text("Installed").font("headline"));
    if plugins.installed.is_empty() {
        nodes.push(caption("No plugins installed."));
    }
    for (n, p) in plugins.installed.iter().enumerate() {
        let state = if p.enabled { "Enabled" } else { "Disabled" };
        let actions = menu(
            "",
            [
                button(if p.enabled { "Disable" } else { "Enable" }, &format!("plugin_act:{}:{n}", if p.enabled { "disable" } else { "enable" }))
                    .icon(if p.enabled { "pause.circle" } else { "play.circle" }),
                button("Update", &format!("plugin_act:update:{n}")).icon("arrow.down.circle"),
                divider(),
                button("Uninstall", &format!("plugin_act:uninstall:{n}")).icon("trash"),
            ],
        )
        .icon("ellipsis.circle")
        .help("Plugin actions");
        nodes.push(card([hstack([
            vstack([
                text(&p.id).font("headline"),
                caption(&format!("{} · {} · {}", if p.version.is_empty() { "?" } else { &p.version }, scope_label(&p.scope), state)),
            ])
            .spacing(2.0)
            .align("leading"),
            spacer(),
            actions,
        ])
        .spacing(8.0)]));
    }

    nodes.push(text("Browse").font("headline"));
    nodes.push(
        hstack([
            text_field("plugin_query", &format!("Search {} plugins…", plugins.available.len()))
                .value(s.plugin_query.as_str())
                .on_change("plugin_query"),
            picker("plugin_scope", "Install for", PLUGIN_SCOPES),
        ])
        .spacing(8.0),
    );
    let found = customize::search_plugins(plugins, &s.plugin_query, PLUGIN_RESULTS);
    if found.is_empty() {
        nodes.push(caption(if plugins.available.is_empty() { "Add a marketplace to find plugins." } else { "No plugins match." }));
    }
    for p in found {
        nodes.push(card([hstack([
            vstack([
                hstack([text(&p.name).font("headline"), caption(&p.marketplace)]).spacing(6.0),
                text(first_sentence(&p.description)).font("caption").max_lines(2),
            ])
            .spacing(2.0)
            .align("leading"),
            spacer(),
            button("Install", &format!("plugin_install:{}", p.id)).disabled(s.plugins_loading),
        ])
        .spacing(8.0)]));
    }

    nodes.push(text("Marketplaces").font("headline"));
    for m in &plugins.marketplaces {
        nodes.push(
            hstack([
                vstack([text(&m.name), caption(&m.source)]).spacing(2.0).align("leading"),
                spacer(),
                button("Remove", &format!("market_remove:{}", m.name)).icon("trash").icon_only().borderless().help("Remove this marketplace"),
            ])
            .spacing(8.0),
        );
    }
    nodes.push(
        hstack([
            text_field("market_source", "owner/repo, a URL or a folder").on_submit("market_add"),
            button("Add", "market_add").icon("plus"),
            button("Update All", "market_update").icon("arrow.clockwise").help("Fetch the marketplaces' latest plugin lists"),
        ])
        .spacing(8.0),
    );
    nodes
}

fn scope_label(scope: &str) -> &str {
    PLUGIN_SCOPES.iter().find(|(s, _)| *s == scope).map_or(scope, |(_, label)| label)
}

// ── Skills ───────────────────────────────────────────────────────────────

fn skills(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Choose how each skill reaches Claude and the / menu.")];
    let Some(skills) = &s.skills else {
        nodes.push(waiting("skills"));
        return nodes;
    };
    nodes.push(text_field("skill_query", &format!("Filter {} skills…", skills.len())).value(s.skill_query.as_str()).on_change("skill_query"));
    let q = s.skill_query.trim().to_lowercase();
    let shown = skills.iter().filter(|k| q.is_empty() || k.name.to_lowercase().contains(&q) || k.description.to_lowercase().contains(&q));
    for skill in shown {
        let state_label = SKILL_STATES.iter().find(|(st, ..)| *st == skill.state).map_or(skill.state.as_str(), |(_, l, _)| l);
        let control = match skill.lock_reason() {
            Some(reason) => text(&format!("{state_label} · locked")).font("caption").foreground("secondary").help(reason),
            None => menu(
                state_label,
                SKILL_STATES.iter().map(|(st, label, help)| {
                    button(label, &format!("skill_state:{st}:{}", skill.name)).checked(skill.state == *st).help(help)
                }),
            )
            .chip()
            .help("How Claude sees this skill"),
        };
        let mut meta = skill.source.clone();
        if skill.tokens > 0 {
            meta.push_str(&format!(" · {} tokens", skill.tokens));
        }
        nodes.push(card([hstack([
            vstack([
                hstack([text(&skill.display_name).font("headline"), caption(&meta)]).spacing(6.0),
                text(first_sentence(&skill.description)).font("caption").max_lines(2),
            ])
            .spacing(2.0)
            .align("leading"),
            spacer(),
            control,
        ])
        .spacing(8.0)]));
    }
    nodes
}

// ── Hooks ────────────────────────────────────────────────────────────────

fn hooks(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Commands Claude Code runs at points of a session, such as after an edit.")];
    let Some(hooks) = &s.hooks else {
        nodes.push(waiting("hooks"));
        return nodes;
    };
    if let Some(locked) = &hooks.locked {
        nodes.push(label(locked, "lock").font("caption").foreground("orange"));
    }
    if hooks.hooks.is_empty() {
        nodes.push(caption("No hooks yet."));
    }
    for (n, h) in hooks.hooks.iter().enumerate() {
        let when = if h.matcher.is_empty() { h.event.clone() } else { format!("{} · {}", h.event, h.matcher) };
        let mut row = vec![
            vstack([text(&when).font("headline"), text(&h.text).font("code").max_lines(3).selectable(), caption(&h.source_label)])
                .spacing(2.0)
                .align("leading"),
            spacer(),
        ];
        if h.editable.is_some() && hooks.locked.is_none() {
            row.push(button("Remove", &format!("hook_remove:{n}")).icon("trash").icon_only().borderless().help("Remove this hook"));
        }
        nodes.push(card([hstack(row).spacing(8.0).top_aligned()]));
    }
    if hooks.locked.is_none() && !hooks.events.is_empty() {
        let events: Vec<(&str, &str)> = hooks.events.iter().map(|(name, _, _)| (name.as_str(), name.as_str())).collect();
        let chosen = if s.hook_event.is_empty() { hooks.events[0].0.as_str() } else { s.hook_event.as_str() };
        let (summary, matcher) = hooks.events.iter().find(|(n, ..)| n == chosen).map_or(("", false), |(_, sum, m)| (sum.as_str(), *m));
        let mut form = vec![
            text("Add Hook").font("headline"),
            hstack([picker("hook_event", "When", &events).on_change("hook_event"), caption(summary)]).spacing(8.0),
        ];
        if matcher {
            form.push(text_field("hook_matcher", "Matcher, e.g. Edit|Write (empty: all)"));
        }
        form.push(text_field("hook_command", "Command, e.g. cargo fmt").on_submit("hook_add"));
        form.push(hstack([picker("hook_source", "Save in", HOOK_SOURCES), spacer(), button("Add Hook", "hook_add").icon("plus").prominent()]).spacing(8.0));
        nodes.push(card(form));
    }
    nodes
}

// ── Memory ───────────────────────────────────────────────────────────────

fn memory(s: &State) -> Vec<Node> {
    let mut nodes = vec![hstack([
        caption("Instructions Claude reads in every session, and what it has saved to remember."),
        spacer(),
        // The agent drafts the project's instructions file.
        button("Draft for Me", "memory_draft").icon("sparkles").help("Ask the agent to write CLAUDE.md / AGENTS.md from this repository"),
    ])
    .spacing(8.0)];
    let Some(memory) = &s.memory else {
        nodes.push(waiting("memory"));
        return nodes;
    };
    if let Some((on, switchable)) = memory.auto_memory {
        nodes.push(card([hstack([
            vstack([text("Auto memory").font("headline"), caption(if on { "On: Claude saves notes it wants to remember." } else { "Off." })])
                .spacing(2.0)
                .align("leading"),
            spacer(),
            button(if on { "Turn Off" } else { "Turn On" }, "memory_auto").disabled(!switchable),
        ])
        .spacing(8.0)]));
    }
    let groups = [("files", "Instructions (CLAUDE.md)", &memory.files), ("memories", "Saved memories", &memory.memories), ("folders", "Folders", &memory.folders)];
    for (kind, title, list) in groups {
        if list.is_empty() {
            continue;
        }
        nodes.push(text(title).font("headline"));
        for (n, f) in list.iter().enumerate() {
            let open = if f.exists { "Open" } else { "Create" };
            nodes.push(
                hstack([
                    vstack([text(&f.label), caption(if f.description.is_empty() { &f.path } else { &f.description })]).spacing(2.0).align("leading"),
                    spacer(),
                    button(open, &format!("memory_open:{kind}:{n}")).help(&f.path),
                ])
                .spacing(8.0),
            );
        }
    }
    nodes
}

// ── Agents ───────────────────────────────────────────────────────────────

fn agents(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("Subagents Claude can hand work to. Custom ones are Markdown files in .claude/agents.")];
    let Some(agents) = &s.agents else {
        nodes.push(waiting("agents"));
        return nodes;
    };
    for (n, a) in agents.iter().enumerate() {
        let mut row = vec![
            vstack([text(&a.name).font("headline"), text(first_sentence(&a.description)).font("caption").max_lines(2)])
                .spacing(2.0)
                .align("leading"),
            spacer(),
        ];
        row.push(match a.path {
            Some(_) => button("Open", &format!("agent_open:{n}")),
            None => caption("Built in"),
        });
        nodes.push(card([hstack(row).spacing(8.0)]));
    }
    nodes.push(card([
        text("New Agent").font("headline"),
        text_field("agent_name", "Name, e.g. code-reviewer"),
        text_field("agent_description", "When Claude should use it, e.g. Reviews diffs for bugs before a commit"),
        hstack([
            picker("agent_scope", "Save in", &[("project", "This project"), ("user", "All projects")]),
            spacer(),
            button("Create and Open", "agent_add").icon("plus").prominent(),
        ])
        .spacing(8.0),
    ]));
    nodes
}

// ── Output style ─────────────────────────────────────────────────────────

fn styles(s: &State) -> Vec<Node> {
    let mut nodes = vec![caption("How Claude writes its replies. Applies from your next message.")];
    let Some(styles) = &s.styles else {
        nodes.push(waiting("output styles"));
        return nodes;
    };
    for name in &styles.available {
        let current = *name == styles.current;
        nodes.push(
            hstack([
                image(if current { "largecircle.fill.circle" } else { "circle" }).foreground(if current { "accent" } else { "secondary" }),
                text(name),
                spacer(),
                button(if current { "In Use" } else { "Use" }, &format!("style:{name}")).disabled(current),
            ])
            .spacing(8.0),
        );
    }
    nodes.push(card([
        text("New Style").font("headline"),
        text_field("style_name", "Name, e.g. Terse"),
        text_field("style_description", "What it's for"),
        hstack([
            picker("style_scope", "Save in", &[("project", "This project"), ("user", "All projects")]),
            spacer(),
            button("Create and Open", "style_add").icon("plus").prominent(),
        ])
        .spacing(8.0),
    ]));
    nodes
}
