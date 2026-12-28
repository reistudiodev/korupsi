//! The source-control hub: one page with four tabs.
//!
//! - **Changes** (C2): pick what the diff is against: this conversation's
//!   edits (the Review sheet), uncommitted work, the branch against its
//!   base, or one commit; hide whitespace.
//! - **Pull Requests** (C4, C5): saved views, a PR's files (mark viewed,
//!   draft line comments), checks, commits, conversation, a review
//!   (comment / approve / request changes), reviewers, check out in a
//!   worktree, and the AI review guide.
//! - **Issues** (C9): the project's tracker; start a chat on an issue.
//! - **Linked** (C10): the PRs and issues this conversation is about.
//!
//! Actions are `scm_…` (handled in `hub_actions.rs`).

use korupsi_plugin_sdk::view::*;

use crate::issues::{Binding, Issue, Provider};
use crate::review_guide::Guide;
use crate::scm::{CommitRow, DiffSource, DraftComment, FileDiff, PrDetail, PrRow, SavedView};
use crate::state::State;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Changes,
    PullRequests,
    Issues,
    Linked,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Changes, Tab::PullRequests, Tab::Issues, Tab::Linked];

    pub fn id(self) -> &'static str {
        match self {
            Tab::Changes => "changes",
            Tab::PullRequests => "prs",
            Tab::Issues => "issues",
            Tab::Linked => "linked",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Changes => "Changes",
            Tab::PullRequests => "Pull Requests",
            Tab::Issues => "Issues",
            Tab::Linked => "Linked",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Tab::Changes => "plusminus",
            Tab::PullRequests => "arrow.triangle.pull",
            Tab::Issues => "smallcircle.filled.circle",
            Tab::Linked => "link",
        }
    }

    pub fn from_id(id: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.id() == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrSection {
    #[default]
    Files,
    Checks,
    Commits,
    Conversation,
    Guide,
}

impl PrSection {
    pub const ALL: [PrSection; 5] = [PrSection::Files, PrSection::Checks, PrSection::Commits, PrSection::Conversation, PrSection::Guide];

    pub fn id(self) -> &'static str {
        match self {
            PrSection::Files => "files",
            PrSection::Checks => "checks",
            PrSection::Commits => "commits",
            PrSection::Conversation => "conversation",
            PrSection::Guide => "guide",
        }
    }

    fn label(self) -> &'static str {
        match self {
            PrSection::Files => "Files",
            PrSection::Checks => "Checks",
            PrSection::Commits => "Commits",
            PrSection::Conversation => "Conversation",
            PrSection::Guide => "Review Guide",
        }
    }

    pub fn from_id(id: &str) -> Option<PrSection> {
        PrSection::ALL.into_iter().find(|t| t.id() == id)
    }
}

#[derive(Debug, Default)]
pub struct ScmState {
    pub open: bool,
    pub tab: Tab,
    /// What is loading ("Loading pull requests…"); None: idle.
    pub busy: Option<String>,
    pub message: Option<(String, bool)>,
    /// The repository the hub works on (the chat's worktree or workspace).
    pub repo: Option<String>,
    // C2
    pub source: DiffSource,
    pub base: Option<String>,
    pub files: Vec<FileDiff>,
    pub commits: Vec<CommitRow>,
    pub selected: Option<String>,
    pub patch: Option<String>,
    pub ignore_space: bool,
    // C4
    pub views: Vec<SavedView>,
    pub view: usize,
    pub prs: Vec<PrRow>,
    pub prs_loaded: bool,
    pub pr: Option<PrDetail>,
    pub pr_diff: Option<String>,
    /// Two-click quick-approve armed for this PR number.
    pub approve_armed: Option<u64>,
    /// Discovered GitHub stacked PR chains.
    pub stacks: Vec<Vec<crate::scm::StackBranch>>,
    /// Merge Stack asked once for the stack starting at this PR (S15).
    pub stack_armed: Option<u64>,
    pub pr_file: Option<String>,
    pub section: PrSection,
    pub drafts: Vec<DraftComment>,
    // C5
    pub guide: Option<Guide>,
    // C9
    pub binding: Binding,
    pub issues: Vec<Issue>,
    pub issues_loaded: bool,
    pub connect_open: bool,
    /// The repository is on Bitbucket Cloud.
    pub bitbucket: bool,
    /// On Forgejo/Gitea or Azure DevOps: its token row.
    pub forge: Option<crate::forge::Kind>,
}

fn outcome(s: &ScmState) -> Vec<Node> {
    let mut rows = Vec::new();
    if let Some(what) = &s.busy {
        rows.push(hstack([progress(None).width(60.0), text(what).font("caption").foreground("secondary")]).spacing(8.0));
    }
    rows.extend(crate::view::outcome_line(&s.message));
    rows
}

fn chip(label_text: &str, action: &str, on: bool) -> Node {
    let b = button(label_text, action).chip();
    if on {
        b.prominent()
    } else {
        b
    }
}

fn card(children: Vec<Node>) -> Node {
    vstack(children).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading")
}

/// `path` from the repository's root, as an `open:` action's path.
fn abs(s: &ScmState, path: &str) -> String {
    match &s.repo {
        Some(root) if !path.starts_with('/') => format!("{}/{path}", root.trim_end_matches('/')),
        _ => path.to_string(),
    }
}

fn status_color(status: &str) -> &'static str {
    match status {
        "A" | "?" => "green",
        "D" => "red",
        _ => "orange",
    }
}

pub fn view(s: &State) -> Node {
    let h = &s.scm;
    let head = hstack([
        button("Done", "scm_close").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Source Control", "arrow.triangle.branch").font("headline"),
        spacer(),
        button("Refresh", "scm_refresh").icon("arrow.clockwise").borderless().disabled(h.busy.is_some()),
    ])
    .spacing(8.0)
    .padding(8.0);
    let tabs = hstack(Tab::ALL.into_iter().map(|t| chip(t.label(), &format!("scm_tab:{}", t.id()), h.tab == t).icon(t.icon())).chain([spacer()]))
        .spacing(4.0)
        .padding(6.0);
    let mut rows = outcome(h);
    if h.repo.is_none() {
        rows.push(empty_state("No Repository", "arrow.triangle.branch", "Open a folder in a git repository to see its changes, pull requests and issues."));
    } else {
        rows.extend(match h.tab {
            Tab::Changes => changes(h, s.ui.remove_agent_credits),
            Tab::PullRequests => match &h.pr {
                Some(pr) => pr_page(h, pr),
                None => pr_list(h),
            },
            Tab::Issues => issues(h),
            Tab::Linked => linked(s),
        });
    }
    vstack([head, tabs, divider(), scroll(rows).spacing(8.0).padding(12.0)]).spacing(0.0)
}

// ── Changes (C2) ────────────────────────────────────────────────────────

fn changes(h: &ScmState, drop_credits: bool) -> Vec<Node> {
    let base = h.base.clone().unwrap_or_else(|| "main".into());
    let mut commits: Vec<Node> = h.commits.iter().map(|c| button(&format!("{} {}", c.short, c.subject), &format!("scm_source:commit:{}", c.sha)).help(&format!("{} · {}", c.author, c.when))).collect();
    if commits.is_empty() {
        commits.push(button("No commits", "noop").disabled(true));
    }
    let commits_title = if matches!(h.source, DiffSource::Commit(_)) { h.source.label() } else { "Commits".to_string() };
    let picker = hstack([
        button("This Chat", "review_all").chip().icon("bubble.left").help("What this conversation changed (the Review sheet)"),
        chip("Uncommitted", "scm_source:uncommitted", h.source == DiffSource::Uncommitted),
        chip(&format!("Branch vs {base}"), &format!("scm_source:branch:{base}"), matches!(h.source, DiffSource::Branch(_))),
        menu(&commits_title, commits).icon("clock").chip(),
        spacer(),
        chip("Hide Whitespace", "scm_whitespace", h.ignore_space),
    ])
    .spacing(4.0);
    let mut rows = vec![picker];
    let mut repo_actions = vec![
        button("Pull Main", "scm_auto_pull").icon("arrow.down.circle").chip().help("Fast-forward pull default branch when clean (C12)"),
        button("Publish Repo", "scm_publish_repo").icon("icloud.and.arrow.up").chip().help("Publish this repository via gh (C11)"),
        chip("Remove Agent Credits", "scm_toggle_credits", drop_credits).help("Merge PR leaves agents' Co-Authored-By lines out of the squash commit; people stay"),
        spacer(),
    ];
    if h.repo.as_deref().and_then(|r| crate::scm::has_pre_push_hook(std::path::Path::new(r))).is_some() {
        repo_actions.push(label("Pre-push hook active", "exclamationmark.shield").font("caption").foreground("orange"));
    }
    rows.push(hstack(repo_actions).spacing(6.0));
    let (added, removed) = h.files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
    rows.push(text(&format!("{} · {} file{} · +{added} −{removed}", h.source.label(), h.files.len(), if h.files.len() == 1 { "" } else { "s" })).font("caption").foreground("secondary"));
    if h.files.is_empty() && h.busy.is_none() {
        rows.push(empty_state("No Changes", "checkmark.circle", "Nothing differs for this choice."));
    }
    for f in &h.files {
        let open = h.selected.as_deref() == Some(f.path.as_str());
        let line = hstack([
            text(&f.status).font("monospaced").foreground(status_color(&f.status)),
            button(&f.path, &format!("scm_file:{}", f.path)).borderless(),
            spacer(),
            text(&format!("+{} −{}", f.added, f.removed)).font("caption").foreground("secondary"),
            button("Open", &crate::links::open_action(&abs(h, &f.path), None)).icon("doc.text").icon_only().borderless(),
        ])
        .spacing(6.0);
        let mut card_rows = vec![line];
        if open {
            if let Some(p) = &h.patch {
                card_rows.push(code(if p.trim().is_empty() { "(no textual diff)" } else { p }));
            }
        }
        rows.push(card(card_rows));
    }
    rows
}

// ── Pull requests (C4) ──────────────────────────────────────────────────

fn pr_list(h: &ScmState) -> Vec<Node> {
    let mut views: Vec<Node> = h.views.iter().enumerate().map(|(n, v)| chip(&v.name, &format!("scm_view:{n}"), n == h.view).help(if v.search.is_empty() { "All open" } else { &v.search })).collect();
    views.push(spacer());
    views.push(button("Stacks", "scm_stacks").icon("square.stack.3d.up").chip().help("Discover stacked PR chains (C7)"));
    let mut rows = vec![hstack(views).spacing(4.0)];
    // Bitbucket Cloud: its REST API, with a token kept in the vault.
    if h.bitbucket {
        rows.push(if crate::scm::has_bitbucket_token() {
            hstack([text("Bitbucket token saved in the vault.").font("caption").foreground("secondary"), spacer(), button("Forget Token", "scm_bb_forget").borderless()]).spacing(6.0)
        } else {
            hstack([
                text_field("scm_bb_token", "Bitbucket access token, or email:API token").secure().on_submit("scm_bb_save"),
                button("Save Token", "scm_bb_save"),
            ])
            .spacing(6.0)
        });
    }
    if let Some(kind) = h.forge {
        rows.push(if crate::forge::has_token(kind) {
            hstack([text(&format!("{} token saved in the vault.", kind.label())).font("caption").foreground("secondary"), spacer(), button("Forget Token", "scm_forge_forget").borderless()]).spacing(6.0)
        } else {
            hstack([text_field("scm_forge_token", kind.token_hint()).secure().on_submit("scm_forge_save"), button("Save Token", "scm_forge_save")]).spacing(6.0)
        });
    }
    let current = h.views.get(h.view).map(|v| v.search.clone()).unwrap_or_default();
    rows.push(
        hstack([
            text_field("scm_pr_search", "Search or paste PR URL / #123").value(current).on_submit("scm_pr_search"),
            button("Search", "scm_pr_search"),
            menu(
                "Save View",
                [text_field("scm_view_name", "View name"), button("Save as View", "scm_view_save"), button("Delete This View", "scm_view_delete").destructive()],
            )
            .icon("bookmark")
            .chip(),
        ])
        .spacing(6.0),
    );
    if !h.stacks.is_empty() {
        let mut stack_rows = vec![label("Stacked Pull Requests", "square.stack.3d.up").font("headline")];
        for chain in &h.stacks {
            let root = chain.first().map_or(0, |b| b.number);
            // S15: the whole chain in one go, asked twice.
            let merge = if h.stack_armed == Some(root) {
                button(&format!("Confirm Merge of {} PRs", chain.len()), &format!("scm_stack_merge:{root}")).icon("checkmark.circle.fill").prominent()
            } else {
                button("Merge Stack", &format!("scm_stack_merge:{root}")).icon("arrow.triangle.merge").borderless().help("Merge every PR of this chain, bottom first, each retargeted to the trunk")
            };
            let items: Vec<Node> = chain
                .iter()
                .map(|b| button(&format!("#{} {}", b.number, b.head), &format!("scm_pr:{}", b.number)).chip())
                .chain([spacer(), merge])
                .collect();
            stack_rows.push(hstack(items).spacing(4.0));
        }
        rows.push(vstack(stack_rows).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0));
    }
    if h.prs.is_empty() && h.busy.is_none() {
        rows.push(empty_state(
            if h.prs_loaded { "No Pull Requests" } else { "Pull Requests" },
            "arrow.triangle.pull",
            if h.prs_loaded { "None match this view." } else { "Uses the GitHub CLI (`gh auth login`)." },
        ));
    }
    for p in &h.prs {
        let state = if p.draft { "Draft".to_string() } else { p.state.to_lowercase() };
        let review = match p.review.as_str() {
            "APPROVED" => " · approved",
            "CHANGES_REQUESTED" => " · changes requested",
            "REVIEW_REQUIRED" => " · review required",
            _ => "",
        };
        rows.push(card(vec![
            hstack([button(&format!("#{} {}", p.number, p.title), &format!("scm_pr:{}", p.number)).borderless().font("headline"), spacer()]),
            text(&format!("{} · {} → {} · {state}{review} · {}", p.author, p.head, p.base, p.updated)).font("caption").foreground("secondary"),
        ]));
    }
    rows
}

/// "2.0 KB", "3.1 MB".
fn size_label(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

fn pr_page(h: &ScmState, pr: &PrDetail) -> Vec<Node> {
    let (pass, fail, pending) = pr.check_counts();
    let armed = h.approve_armed == Some(pr.number);
    let approve_btn = if armed {
        button("Confirm Approve ✓", "scm_quick_approve").icon("checkmark.circle.fill").prominent()
    } else {
        button("Approve", "scm_quick_approve").icon("checkmark.circle").borderless()
    };
    let mut rows = vec![
        hstack([
            button("All Pull Requests", "scm_pr_close").icon("chevron.left").borderless(),
            spacer(),
            approve_btn,
            button("Open on GitHub", &format!("open_url:{}", pr.url)).icon("safari").borderless(),
        ]),
        text(&format!("#{} {}", pr.number, pr.title)).font("title"),
        text(&format!(
            "{} · {} → {} · +{} −{} · {}{} · checks {pass}✓ {fail}✗ {pending}…",
            pr.author,
            pr.head,
            pr.base,
            pr.added,
            pr.removed,
            if pr.draft { "draft" } else { pr.state.as_str() },
            if pr.review.is_empty() { String::new() } else { format!(" · {}", pr.review.to_lowercase().replace('_', " ")) },
        ))
        .font("caption")
        .foreground("secondary"),
        hstack([
            button("Check Out in Worktree", "scm_pr_checkout").icon("arrow.triangle.branch").chip(),
            button("Start Chat About It", "scm_pr_chat").icon("bubble.left.and.bubble.right").chip(),
            button("Link to This Chat", "scm_pr_link").icon("link").chip(),
            button("Watch from This Chat", "scm_pr_watch").icon("eye").chip().help("Fix failing CI and review comments, auto-merge, archive the chat when merged"),
            spacer(),
        ])
        .spacing(4.0),
        hstack([
            text_field("scm_reviewer", "Request reviewers: login, login"),
            button("Request", "scm_pr_reviewer").icon("person.badge.plus"),
        ])
        .spacing(6.0),
    ];
    if !pr.reviewers.is_empty() {
        rows.push(text(&format!("Waiting on: {}", pr.reviewers.join(", "))).font("caption").foreground("secondary"));
    }
    rows.push(hstack(PrSection::ALL.into_iter().map(|t| chip(t.label(), &format!("scm_pr_section:{}", t.id()), h.section == t)).chain([spacer()])).spacing(4.0));
    match h.section {
        PrSection::Files => rows.extend(pr_files(h, pr)),
        PrSection::Checks => {
            if pr.checks.is_empty() {
                rows.push(text("No checks reported.").font("caption").foreground("secondary"));
            }
            for c in &pr.checks {
                let (icon, color) = match c.state.as_str() {
                    "pass" => ("checkmark.circle.fill", "green"),
                    "fail" => ("xmark.circle.fill", "red"),
                    _ => ("circle.dotted", "orange"),
                };
                let mut line = vec![image(icon).foreground(color), text(&c.name), spacer()];
                if c.url.starts_with("https://") {
                    line.push(button("Details", &format!("open_url:{}", c.url)).borderless());
                }
                rows.push(hstack(line).spacing(6.0));
            }
            // S7: what the runs on its head kept.
            if !pr.artifacts.is_empty() {
                rows.push(text("Artifacts").font("headline"));
            }
            for a in &pr.artifacts {
                let mut line = vec![image("shippingbox"), text(&a.name), text(&format!("{} · {}", a.run, size_label(a.size))).font("caption").foreground("secondary"), spacer()];
                line.push(if a.expired {
                    text("Expired").font("caption").foreground("secondary")
                } else {
                    button("Download", &format!("scm_artifact:{}:{}", a.run_id, a.name)).icon("arrow.down.circle").borderless()
                });
                rows.push(hstack(line).spacing(6.0));
            }
        }
        PrSection::Commits => {
            for c in &pr.commits {
                rows.push(
                    hstack([
                        text(&c.short).font("monospaced").foreground("secondary"),
                        text(&c.subject).max_lines(1),
                        spacer(),
                        text(&c.author).font("caption").foreground("secondary"),
                        button("Diff", &format!("scm_source:commit:{}", c.sha)).borderless().help("Show this commit in Changes (needs it fetched)"),
                    ])
                    .spacing(6.0),
                );
            }
        }
        PrSection::Conversation => {
            if !pr.body.trim().is_empty() {
                rows.push(card(vec![text(&pr.author).font("headline"), markdown(&pr.body)]));
            }
            for c in &pr.comments {
                let who = if c.state.is_empty() { c.author.clone() } else { format!("{} — {}", c.author, c.state.to_lowercase().replace('_', " ")) };
                let mut parts = vec![text(&who).font("headline")];
                if !c.body.is_empty() {
                    parts.push(markdown(&c.body));
                }
                rows.push(card(parts));
            }
        }
        PrSection::Guide => rows.extend(guide(h)),
    }
    if matches!(h.section, PrSection::Files | PrSection::Conversation) {
        rows.push(divider());
        rows.push(text(&format!("Review{}", if h.drafts.is_empty() { String::new() } else { format!(" · {} draft comment{}", h.drafts.len(), if h.drafts.len() == 1 { "" } else { "s" }) })).font("headline"));
        rows.push(text_field("scm_review_body", "Leave a review…").multiline(5));
        rows.push(
            hstack([
                spacer(),
                button("Comment", "scm_review:comment"),
                button("Request Changes", "scm_review:request_changes").destructive(),
                button("Approve", "scm_review:approve").prominent(),
            ])
            .spacing(6.0),
        );
    }
    rows
}

fn pr_files(h: &ScmState, pr: &PrDetail) -> Vec<Node> {
    let viewed = pr.files.iter().filter(|f| f.viewed).count();
    let mut rows = vec![hstack([text(&format!("{viewed} of {} viewed", pr.files.len())).font("caption").foreground("secondary"), spacer()])];
    if !pr.files.is_empty() {
        rows.push(progress(Some(viewed as f64 / pr.files.len() as f64)));
    }
    for f in &pr.files {
        let open = h.pr_file.as_deref() == Some(f.path.as_str());
        let line = hstack([
            button(if f.viewed { "Viewed" } else { "Mark Viewed" }, &format!("scm_pr_viewed:{}", f.path))
                .icon(if f.viewed { "checkmark.square.fill" } else { "square" })
                .icon_only()
                .borderless()
                .help(if f.viewed { "Viewed — click to unmark" } else { "Mark as viewed" }),
            button(&f.path, &format!("scm_pr_file:{}", f.path)).borderless().foreground(if f.viewed { "secondary" } else { "primary" }),
            spacer(),
            text(&format!("+{} −{}", f.added, f.removed)).font("caption").foreground("secondary"),
        ])
        .spacing(6.0);
        let mut parts = vec![line];
        if open {
            let patch = h.pr_diff.as_deref().map(|d| crate::scm::file_patch(d, &f.path)).unwrap_or_default();
            parts.push(code(if patch.trim().is_empty() { "(loading the diff…)" } else { &patch }));
            for (n, d) in h.drafts.iter().enumerate().filter(|(_, d)| d.path == f.path) {
                parts.push(
                    hstack([
                        label(&format!("Line {}: {}", d.line, d.body), "text.bubble").font("caption"),
                        spacer(),
                        button("Remove", &format!("scm_draft_remove:{n}")).icon("xmark").icon_only().borderless(),
                    ])
                    .spacing(6.0),
                );
            }
            parts.push(
                hstack([
                    text_field("scm_draft_line", "Line").width(60.0),
                    text_field("scm_draft_body", "Comment on this line (sent with the review)"),
                    button("Add", "scm_draft_add").icon("plus.bubble"),
                ])
                .spacing(6.0),
            );
        }
        rows.push(card(parts));
    }
    rows
}

// ── Review guide (C5) ───────────────────────────────────────────────────

fn guide(h: &ScmState) -> Vec<Node> {
    let Some(g) = &h.guide else {
        return vec![
            text("An ordered tour of this PR: what to read first and what to check there. Claude reads the code read-only in a temporary worktree; your checkout isn't touched.")
                .font("caption")
                .foreground("secondary"),
            hstack([spacer(), button("Write Review Guide", "scm_guide").prominent().icon("map").disabled(h.busy.is_some())]),
        ];
    };
    let mut rows = Vec::new();
    if !g.summary.is_empty() {
        rows.push(markdown(&g.summary));
    }
    for (n, stop) in g.stops.iter().enumerate() {
        rows.push(card(vec![
            hstack([
                text(&format!("{}.", n + 1)).font("headline").foreground("accent"),
                text(&stop.title).font("headline"),
                spacer(),
                button(&format!("{}:{}", stop.file, stop.line), &crate::links::open_action(&abs(h, &stop.file), Some(stop.line))).borderless().font("monospaced"),
            ])
            .spacing(6.0),
            markdown(&stop.note),
        ]));
    }
    rows.push(hstack([spacer(), button("Write Again", "scm_guide_again").icon("arrow.clockwise").disabled(h.busy.is_some())]));
    rows
}

// ── Issues (C9) ─────────────────────────────────────────────────────────

fn issues(h: &ScmState) -> Vec<Node> {
    let b = &h.binding;
    let source = if b.team.is_empty() { format!("{} · this repository", b.provider.label()) } else { format!("{} · {}", b.provider.label(), b.team) };
    let mut rows = vec![hstack([label(&source, "tray.full").font("subheadline"), spacer(), chip("Connect…", "scm_issues_connect", h.connect_open).icon("gearshape")]).spacing(6.0)];
    if h.connect_open {
        let options: Vec<(&str, &str)> = Provider::ALL.iter().map(|p| (p.id(), p.label())).collect();
        let mut form = vec![
            picker("scm_issue_provider", "Tracker", &options).value(b.provider.id()),
            text_field("scm_issue_team", b.provider.team_hint()).value(b.team.clone()).labeled("Team or project", ""),
        ];
        if b.provider == Provider::Jira {
            form.push(text_field("scm_issue_site", "https://acme.atlassian.net").value(b.site.clone()).labeled("Site", ""));
            form.push(text_field("scm_issue_email", "you@acme.com").value(b.email.clone()).labeled("E-mail", ""));
        }
        if matches!(b.provider, Provider::Linear | Provider::Jira) {
            form.push(text_field("scm_issue_key", "API key (kept in the vault; empty keeps the saved one)").secure().labeled("API key", ""));
        } else {
            form.push(text(&format!("{} signs in through its CLI.", b.provider.label())).font("caption").foreground("secondary"));
        }
        form.push(hstack([spacer(), button("Save", "scm_issues_save").prominent()]));
        rows.push(card(form));
    }
    rows.push(hstack([text_field("scm_issue_search", "Search issues").on_submit("scm_issues_refresh"), button("Search", "scm_issues_refresh")]).spacing(6.0));
    if h.issues.is_empty() && h.busy.is_none() {
        rows.push(empty_state(if h.issues_loaded { "No Open Issues" } else { "Issues" }, "tray", if h.issues_loaded { "Nothing open matches." } else { "Refresh to load this project's issues." }));
    }
    for (n, i) in h.issues.iter().enumerate() {
        let mut meta = vec![i.state.clone()];
        if !i.assignee.is_empty() {
            meta.push(i.assignee.clone());
        }
        if !i.labels.is_empty() {
            meta.push(i.labels.join(", "));
        }
        if !i.updated.is_empty() {
            meta.push(i.updated.clone());
        }
        rows.push(card(vec![
            hstack([button(&format!("{} {}", i.key, i.title), &format!("open_url:{}", i.url)).borderless().font("headline"), spacer()]),
            hstack([
                text(&meta.join(" · ")).font("caption").foreground("secondary"),
                spacer(),
                button("Link", &format!("scm_issue_link:{n}")).icon("link").borderless(),
                button("Start Chat", &format!("scm_issue_chat:{n}")).icon("bubble.left").chip(),
            ])
            .spacing(6.0),
        ]));
    }
    rows
}

// ── Linked (C10) ────────────────────────────────────────────────────────

fn linked(s: &State) -> Vec<Node> {
    let items = s.session_id.as_deref().map(|id| s.meta.links_of(id)).unwrap_or_default();
    let mut rows = Vec::new();
    if s.session_id.is_none() {
        rows.push(text("Linked items belong to a conversation: send a message first.").font("caption").foreground("secondary"));
    } else if items.is_empty() {
        rows.push(empty_state("Nothing Linked", "link", "Link a pull request or issue from their tabs, or paste its URL below."));
    }
    for item in items {
        let icon = if item.kind == "pr" { "arrow.triangle.pull" } else { "smallcircle.filled.circle" };
        rows.push(card(vec![hstack([
            image(icon).foreground("accent"),
            button(&format!("{} {}", item.key, item.title), &format!("open_url:{}", item.url)).borderless(),
            spacer(),
            text(&item.provider).font("caption").foreground("secondary"),
            button("Unlink", &format!("scm_unlink:{}", item.url)).icon("xmark").icon_only().borderless(),
        ])
        .spacing(6.0)]));
    }
    if s.session_id.is_some() {
        rows.push(hstack([text_field("scm_link_url", "Paste a PR or issue URL").on_submit("scm_link_add"), button("Link", "scm_link_add")]).spacing(6.0));
    }
    rows
}

/// A pasted URL as a linked item: its kind, tracker and key.
pub fn item_from_url(url: &str) -> Option<crate::session_meta::LinkedItem> {
    let url = url.trim();
    if !url.starts_with("https://") {
        return None;
    }
    let parts: Vec<&str> = url.trim_end_matches('/').split('/').collect();
    let last = *parts.last()?;
    let has = |seg: &str| parts.iter().any(|p| *p == seg);
    let (kind, provider, key) = if url.contains("linear.app") && has("issue") {
        let i = parts.iter().position(|p| *p == "issue")?;
        ("issue", "linear", parts.get(i + 1)?.to_string())
    } else if has("browse") {
        ("issue", "jira", last.to_string())
    } else if has("pull") || has("merge_requests") {
        ("pr", if url.contains("gitlab") { "gitlab" } else { "github" }, format!("#{last}"))
    } else if has("issues") {
        ("issue", if url.contains("gitlab") { "gitlab" } else { "github" }, format!("#{last}"))
    } else {
        return None;
    };
    Some(crate::session_meta::LinkedItem { kind: kind.into(), provider: provider.into(), key, title: String::new(), url: url.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_urls_become_linked_items() {
        let pr = item_from_url("https://github.com/o/r/pull/12").unwrap();
        assert_eq!((pr.kind.as_str(), pr.provider.as_str(), pr.key.as_str()), ("pr", "github", "#12"));
        let mr = item_from_url("https://gitlab.com/g/p/-/merge_requests/3/").unwrap();
        assert_eq!((mr.provider.as_str(), mr.key.as_str()), ("gitlab", "#3"));
        let li = item_from_url("https://linear.app/acme/issue/ENG-4/fix-it").unwrap();
        assert_eq!((li.provider.as_str(), li.key.as_str()), ("linear", "ENG-4"));
        let ji = item_from_url("https://acme.atlassian.net/browse/PROJ-9").unwrap();
        assert_eq!((ji.kind.as_str(), ji.key.as_str()), ("issue", "PROJ-9"));
        assert!(item_from_url("http://x/pull/1").is_none());
        assert!(item_from_url("https://example.com/about").is_none());
    }

    #[test]
    fn the_hub_renders_each_tab() {
        let mut s = State::new();
        s.scm.open = true;
        s.scm.repo = Some("/repo".into());
        s.scm.files = vec![FileDiff { path: "src/a.rs".into(), status: "M".into(), added: 2, removed: 1 }];
        s.scm.selected = Some("src/a.rs".into());
        s.scm.patch = Some("+x".into());
        let json = view(&s).to_json().to_string();
        assert!(json.contains("scm_source:uncommitted") && json.contains("src/a.rs") && json.contains("+x"), "{json}");

        s.scm.tab = Tab::PullRequests;
        s.scm.views = crate::scm::builtin_views();
        s.scm.prs = vec![PrRow { number: 4, title: "Fix".into(), ..PrRow::default() }];
        assert!(view(&s).to_json().to_string().contains("scm_pr:4"));
        s.scm.pr = Some(PrDetail { number: 4, title: "Fix".into(), files: vec![crate::scm::PrFile { path: "a.rs".into(), ..Default::default() }], ..PrDetail::default() });
        let json = view(&s).to_json().to_string();
        assert!(json.contains("scm_pr_viewed:a.rs") && json.contains("scm_review:approve"), "{json}");
        s.scm.section = PrSection::Guide;
        assert!(view(&s).to_json().to_string().contains("scm_guide"));

        s.scm.tab = Tab::Issues;
        s.scm.issues = vec![Issue { key: "#1".into(), title: "Bug".into(), url: "https://x".into(), ..Issue::default() }];
        assert!(view(&s).to_json().to_string().contains("scm_issue_chat:0"));

        s.scm.tab = Tab::Linked;
        s.session_id = Some("s1".into());
        s.meta.link("s1", item_from_url("https://github.com/o/r/pull/4").unwrap());
        assert!(view(&s).to_json().to_string().contains("scm_unlink:https://github.com/o/r/pull/4"));
    }
}
