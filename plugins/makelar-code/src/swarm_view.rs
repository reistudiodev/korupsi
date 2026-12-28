//! Cross-Engine Swarm Overview panel: displays the active
//! swarm's worker roster (engine, model, isolated branch, status), Merge/Kill
//! controls, and the live shared message board feed.

use korupsi_plugin_sdk::view::*;

use crate::state::State;

pub fn swarm_view(s: &State) -> Node {
    let head = hstack([
        button("Done", "toggle_swarm").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Swarm Overview", "person.3").font("headline"),
        spacer(),
    ])
    .spacing(8.0)
    .padding(8.0);

    let Some(board) = &s.swarm_board else {
        return vstack([
            head,
            divider(),
            vstack([text("No active swarm in this tab. Type `/swarm <goal>` in the composer to start one.").font("caption").foreground("secondary")]).padding(16.0),
        ])
        .spacing(0.0);
    };

    let snap = board.snapshot();
    let mut content: Vec<Node> = vec![
        text(&snap.title).font("headline"),
        text(&format!("Swarm ID: {} · {} worker(s) · {} message(s)", snap.id, snap.members.len(), snap.messages.len()))
            .font("caption")
            .foreground("secondary"),
        text("Workers").font("headline"),
    ];

    if snap.members.is_empty() {
        content.push(text("No workers spawned yet. The coordinator will add workers with swarm_add.").font("caption").foreground("secondary"));
    }
    for m in &snap.members {
        let mut meta = format!("{} · {} · {}", m.status.as_str(), m.engine, m.model);
        if let Some(br) = &m.branch {
            meta.push_str(&format!(" · ⎇ {br}"));
        }
        let mut actions = Vec::new();
        if m.branch.is_some() && m.status == agent_runtime::swarm::WorkerStatus::Done {
            actions.push(button("Merge Branch", &format!("swarm_merge:{}", m.name)).icon("arrow.triangle.merge"));
        }
        if m.status == agent_runtime::swarm::WorkerStatus::Working || m.status == agent_runtime::swarm::WorkerStatus::Waiting {
            actions.push(button("Kill", &format!("swarm_kill:{}", m.name)).icon("xmark.circle"));
        }
        content.push(
            vstack([
                hstack([
                    vstack([
                        text(&format!("@{}", m.name)).font("headline"),
                        text(&meta).font("caption").foreground("secondary"),
                    ])
                    .spacing(2.0)
                    .align("leading"),
                    spacer(),
                    hstack(actions).spacing(6.0),
                ])
                .spacing(8.0),
                text(&m.brief).font("caption").max_lines(2),
            ])
            .spacing(6.0)
            .padding(10.0)
            .background("fill")
            .corner_radius(8.0)
            .bordered()
            .align("leading"),
        );
    }

    content.push(text("Shared Message Board").font("headline"));
    if snap.messages.is_empty() {
        content.push(text("No board messages yet.").font("caption").foreground("secondary"));
    }
    for msg in snap.messages.iter().rev().take(25).rev() {
        let target = msg.to.as_deref().map(|t| format!(" → @{t}")).unwrap_or_default();
        content.push(
            vstack([
                text(&format!("#{} {}{target}", msg.seq, msg.from)).font("caption").foreground("secondary"),
                text(&msg.body).font("caption").max_lines(4),
            ])
            .spacing(2.0)
            .padding(8.0)
            .background("fill")
            .corner_radius(6.0)
            .align("leading"),
        );
    }

    vstack([head, divider(), scroll(content).spacing(10.0).padding(12.0)]).spacing(0.0)
}
