//! The actions of the source-control hub (`scm_…`, `scm_view.rs`) and the
//! Automations page (`auto_…`, `automation_view.rs`). Git, `gh` and the
//! trackers run on workers; the page shows what loads meanwhile.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use korupsi_plugin_sdk::app::{Ui, Values};

use agent_runtime::durable::{self, APPROVE};

use crate::issues::{self, Binding, Provider};
use crate::scm::{self, DiffSource, DraftComment, ReviewEvent, SavedView};
use crate::scm_view::{PrSection, Tab};
use crate::session_meta::LinkedItem;
use crate::state::{Change, ItemKind, State};
use crate::webhook_triggers::{self as hooks, Target};
use crate::{hub, lock, review_guide, value, worktree_cleanup, ClaudePanel};

/// Closes the panel's other full pages.
fn close_pages(s: &mut State) {
    s.settings_open = false;
    s.history_open = false;
    s.usage_open = false;
    s.tasks_open = false;
    s.agent_map_open = false;
    s.customize_open = false;
    s.feedback_open = false;
}

fn git_root(dir: &str) -> Option<String> {
    let out = std::process::Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(dir).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|r| !r.is_empty())
}

/// The vault entry for Bitbucket's token.
const BITBUCKET_SECRET: &str = "bitbucket_token";

fn data_dir(s: &State) -> Option<PathBuf> {
    s.data_dir.as_deref().map(PathBuf::from)
}

impl ClaudePanel {
    /// Runs `work` on a worker with the page showing `what`, then `apply`
    /// to this tab's state.
    fn hub_job<T: Send + 'static>(&self, automation: bool, what: &str, work: impl FnOnce() -> T + Send + 'static, apply: impl FnOnce(&mut State, T) + Send + 'static) {
        {
            let mut s = lock(&self.state);
            let busy = if automation { &mut s.automation.busy } else { &mut s.scm.busy };
            *busy = Some(what.to_string());
        }
        let (state, renderer): (Arc<Mutex<State>>, _) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let result = work();
            let mut s = lock(&state);
            if automation {
                s.automation.busy = None;
            } else {
                s.scm.busy = None;
            }
            apply(&mut s, result);
            drop(s);
            renderer.mark(Change::Full);
        });
    }

    fn scm_message(&self, text: impl Into<String>, error: bool) {
        lock(&self.state).scm.message = Some((text.into(), error));
    }

    // ── Source control hub ──────────────────────────────────────────────

    /// Opens the hub on `tab`.
    pub(crate) fn open_scm(&mut self, tab: Tab) {
        let (repo, data) = {
            let mut s = lock(&self.state);
            close_pages(&mut s);
            s.automation.open = false;
            s.scm.open = true;
            s.scm.tab = tab;
            s.scm.message = None;
            let dir = s.worktree_dir().or_else(|| s.session_cwd.clone()).or_else(|| s.workspace.clone());
            (dir.as_deref().and_then(git_root), data_dir(&s))
        };
        {
            let mut s = lock(&self.state);
            s.scm.repo = repo.clone();
            s.scm.bitbucket = repo.as_deref().is_some_and(|r| scm::on_bitbucket(Path::new(r)));
            s.scm.forge = repo.as_deref().and_then(|r| crate::forge::of(Path::new(r))).map(|r| r.kind());
            if let Some(data) = &data {
                if let Some(kind) = s.scm.forge.filter(|k| !crate::forge::has_token(*k)) {
                    crate::forge::set_token(kind, korupsi_vault::Vault::open(data.join("vault"), "makelar-code").get(kind.secret()).ok().flatten());
                }
                if s.scm.bitbucket && !scm::has_bitbucket_token() {
                    scm::set_bitbucket_token(korupsi_vault::Vault::open(data.join("vault"), "makelar-code").get(BITBUCKET_SECRET).ok().flatten());
                }
                s.scm.views = scm::load_views(data);
                if let Some(ws) = s.workspace.clone() {
                    s.scm.binding = issues::load_binding(data, &ws);
                }
            }
        }
        self.scm_load_tab();
    }

    /// Loads what the shown tab needs.
    fn scm_load_tab(&mut self) {
        let (tab, has_pr) = {
            let s = lock(&self.state);
            if s.scm.repo.is_none() {
                return;
            }
            (s.scm.tab, s.scm.pr.as_ref().map(|p| p.number))
        };
        match tab {
            Tab::Changes => self.scm_load_changes(),
            Tab::PullRequests => match has_pr {
                Some(n) => self.scm_load_pr(n),
                None => self.scm_load_prs(),
            },
            Tab::Issues => self.scm_load_issues(),
            Tab::Linked => {}
        }
    }

    fn scm_load_changes(&mut self) {
        let (repo, source) = {
            let s = lock(&self.state);
            (s.scm.repo.clone(), s.scm.source.clone())
        };
        let Some(repo) = repo else { return };
        self.hub_job(
            false,
            "Reading the diff…",
            move || {
                let dir = Path::new(&repo);
                let base = scm::default_base(dir);
                let files = scm::files(dir, &source);
                let commits = scm::commits(dir, None, 30);
                (base, files, commits)
            },
            |s, (base, files, commits)| {
                s.scm.base = base;
                s.scm.commits = commits;
                match files {
                    Ok(files) => {
                        if s.scm.selected.as_ref().is_some_and(|p| !files.iter().any(|f| &f.path == p)) {
                            s.scm.selected = None;
                            s.scm.patch = None;
                        }
                        s.scm.files = files;
                    }
                    Err(e) => {
                        s.scm.files.clear();
                        s.scm.message = Some((e, true));
                    }
                }
            },
        );
    }

    fn scm_load_patch(&mut self, path: String) {
        let (repo, source, ws) = {
            let s = lock(&self.state);
            (s.scm.repo.clone(), s.scm.source.clone(), s.scm.ignore_space)
        };
        let Some(repo) = repo else { return };
        self.hub_job(false, "Reading the file's diff…", move || scm::patch(Path::new(&repo), &source, &path, ws), |s, patch| match patch {
            Ok(p) => s.scm.patch = Some(p),
            Err(e) => s.scm.message = Some((e, true)),
        });
    }

    fn scm_load_prs(&mut self) {
        let (repo, search) = {
            let s = lock(&self.state);
            (s.scm.repo.clone(), s.scm.views.get(s.scm.view).map(|v| v.search.clone()).unwrap_or_default())
        };
        let Some(repo) = repo else { return };
        self.scm_search_prs(repo, search);
    }

    fn scm_search_prs(&mut self, repo: String, search: String) {
        self.hub_job(false, "Loading pull requests…", move || scm::list_prs(Path::new(&repo), &search), |s, prs| {
            s.scm.prs_loaded = true;
            match prs {
                Ok(prs) => s.scm.prs = prs,
                Err(e) => {
                    s.scm.prs.clear();
                    s.scm.message = Some((e, true));
                }
            }
        });
    }

    fn scm_load_pr(&mut self, number: u64) {
        let (repo, data) = {
            let s = lock(&self.state);
            (s.scm.repo.clone(), data_dir(&s))
        };
        let Some(repo) = repo else { return };
        self.hub_job(
            false,
            &format!("Loading #{number}…"),
            move || {
                let dir = Path::new(&repo);
                let mut detail = scm::pr_detail(dir, Some(number));
                // Its Actions artifacts: GitHub only.
                let github = !scm::on_gitlab(dir) && !scm::on_bitbucket(dir) && crate::forge::of(dir).is_none();
                if let (Ok(pr), true) = (detail.as_mut(), github) {
                    pr.artifacts = scm::pr_artifacts(dir, &pr.head_sha).unwrap_or_default();
                }
                let diff = scm::pr_diff(dir, number).ok();
                let drafts = data.as_deref().map(|d| scm::load_drafts(d, &repo, number)).unwrap_or_default();
                let guide = match (&detail, data.as_deref()) {
                    (Ok(pr), Some(d)) => review_guide::load(d, &repo, pr),
                    _ => None,
                };
                (detail, diff, drafts, guide)
            },
            |s, (detail, diff, drafts, guide)| match detail {
                Ok(pr) => {
                    s.scm.pr = Some(pr);
                    s.scm.pr_diff = diff;
                    s.scm.drafts = drafts;
                    s.scm.guide = guide;
                }
                Err(e) => s.scm.message = Some((e, true)),
            },
        );
    }

    fn scm_load_issues(&mut self) {
        let (repo, binding, data, search) = {
            let s = lock(&self.state);
            (s.scm.repo.clone(), s.scm.binding.clone(), data_dir(&s), String::new())
        };
        let Some(repo) = repo else { return };
        self.scm_search_issues(repo, binding, data, search);
    }

    fn scm_search_issues(&mut self, repo: String, binding: Binding, data: Option<PathBuf>, search: String) {
        let label = format!("Loading {} issues…", binding.provider.label());
        self.hub_job(false, &label, move || issues::list(Path::new(&repo), &binding, data.as_deref(), &search), |s, list| {
            s.scm.issues_loaded = true;
            match list {
                Ok(list) => s.scm.issues = list,
                Err(e) => {
                    s.scm.issues.clear();
                    s.scm.message = Some((e, true));
                }
            }
        });
    }

    /// Links the shown conversation to `item`, or the next one it starts.
    fn link_here(&mut self, item: LinkedItem) {
        let id = lock(&self.state).session_id.clone();
        match id {
            Some(id) => {
                let key = item.key.clone();
                crate::update_meta(&self.tabs, |m| m.link(&id, item));
                self.scm_message(format!("Linked {key} to this conversation."), false);
            }
            None => {
                let key = item.key.clone();
                lock(&self.state).pending_link = Some(item);
                self.scm_message(format!("{key} will be linked once this conversation starts."), false);
            }
        }
    }

    /// A new tab about `item`, starting with `prompt`, linked to it.
    fn chat_about(&mut self, item: LinkedItem, prompt: String, ui: &mut Ui) {
        let mut tab = lock(&self.state).for_new_tab();
        tab.pending_link = Some(item);
        if self.open_tab(tab) {
            self.send(prompt, ui);
        }
    }

    fn pr_item(pr: &scm::PrDetail) -> LinkedItem {
        let provider = if pr.url.contains("gitlab") { "gitlab" } else { "github" };
        LinkedItem { kind: "pr".into(), provider: provider.into(), key: format!("#{}", pr.number), title: pr.title.clone(), url: pr.url.clone() }
    }

    fn issue_item(binding: &Binding, issue: &issues::Issue) -> LinkedItem {
        LinkedItem { kind: "issue".into(), provider: binding.provider.id().into(), key: issue.key.clone(), title: issue.title.clone(), url: issue.url.clone() }
    }

    pub(crate) fn scm_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "scm_open" => self.open_scm(Tab::from_id(arg).unwrap_or_default()),
            "scm_close" => lock(&self.state).scm.open = false,
            "scm_refresh" => {
                lock(&self.state).scm.message = None;
                self.scm_load_tab();
            }
            "scm_tab" => {
                if let Some(tab) = Tab::from_id(arg) {
                    {
                        let mut s = lock(&self.state);
                        s.scm.tab = tab;
                        s.scm.message = None;
                    }
                    self.scm_load_tab();
                }
            }
            // C2
            "scm_source" => {
                let Some(source) = DiffSource::parse(arg) else { return ui.skip_render() };
                {
                    let mut s = lock(&self.state);
                    s.scm.tab = Tab::Changes;
                    s.scm.source = source;
                    s.scm.selected = None;
                    s.scm.patch = None;
                    s.scm.message = None;
                }
                self.scm_load_changes();
            }
            // `/scm` ▸ Remove Agent Credits.
            "scm_toggle_credits" => {
                let on = !lock(&self.state).ui.remove_agent_credits;
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = crate::settings::write_makelar_key(ws.as_deref(), "removeAgentCredits", &serde_json::json!(on)) {
                    lock(&self.state).scm.message = Some((e, true));
                } else {
                    for conv in self.tabs.all() {
                        lock(&conv.state).ui.remove_agent_credits = on;
                    }
                }
            }
            "scm_bb_save" | "scm_bb_forget" => {
                let token = if action == "scm_bb_save" { value(values, "scm_bb_token").trim().to_owned() } else { String::new() };
                if action == "scm_bb_save" && token.is_empty() {
                    return ui.skip_render();
                }
                let data = data_dir(&lock(&self.state));
                if let Some(data) = data {
                    let vault = korupsi_vault::Vault::open(data.join("vault"), "makelar-code");
                    let saved = if token.is_empty() { vault.delete(BITBUCKET_SECRET).map(|_| String::new()) } else { vault.set(BITBUCKET_SECRET, &token) };
                    if let Err(e) = saved {
                        lock(&self.state).scm.message = Some((e.to_string(), true));
                        return;
                    }
                }
                scm::set_bitbucket_token(Some(token).filter(|t| !t.is_empty()));
                ui.set_value("scm_bb_token", "");
                self.scm_load_tab();
            }
            "scm_forge_save" | "scm_forge_forget" => {
                let Some(kind) = lock(&self.state).scm.forge else { return ui.skip_render() };
                let token = if action == "scm_forge_save" { value(values, "scm_forge_token").trim().to_owned() } else { String::new() };
                if action == "scm_forge_save" && token.is_empty() {
                    return ui.skip_render();
                }
                if let Some(data) = data_dir(&lock(&self.state)) {
                    let vault = korupsi_vault::Vault::open(data.join("vault"), "makelar-code");
                    let saved = if token.is_empty() { vault.delete(kind.secret()).map(|_| String::new()) } else { vault.set(kind.secret(), &token) };
                    if let Err(e) = saved {
                        lock(&self.state).scm.message = Some((e.to_string(), true));
                        return;
                    }
                }
                crate::forge::set_token(kind, Some(token).filter(|t| !t.is_empty()));
                ui.set_value("scm_forge_token", "");
                self.scm_load_tab();
            }
            "scm_whitespace" => {
                let selected = {
                    let mut s = lock(&self.state);
                    s.scm.ignore_space = !s.scm.ignore_space;
                    s.scm.selected.clone()
                };
                if let Some(path) = selected {
                    self.scm_load_patch(path);
                }
            }
            "scm_file" => {
                let again = {
                    let mut s = lock(&self.state);
                    if s.scm.selected.as_deref() == Some(arg) {
                        s.scm.selected = None;
                        s.scm.patch = None;
                        false
                    } else {
                        s.scm.selected = Some(arg.to_string());
                        s.scm.patch = None;
                        true
                    }
                };
                if again {
                    self.scm_load_patch(arg.to_string());
                }
            }
            // C4: the list
            "scm_view" => {
                if let Ok(n) = arg.parse::<usize>() {
                    lock(&self.state).scm.view = n;
                    self.scm_load_prs();
                }
            }
            "scm_pr_search" => {
                let search = value(values, "scm_pr_search").trim().to_string();
                // Pasting a PR URL or `#123` opens it directly.
                if let Some(n) = scm::parse_pr_url(&search) {
                    {
                        let mut s = lock(&self.state);
                        s.scm.section = PrSection::Files;
                        s.scm.pr_file = None;
                        s.scm.guide = None;
                        s.scm.approve_armed = None;
                        s.scm.message = None;
                    }
                    self.scm_load_pr(n);
                } else {
                    let repo = lock(&self.state).scm.repo.clone();
                    if let Some(repo) = repo {
                        self.scm_search_prs(repo, search);
                    }
                }
            }
            "scm_quick_approve" => {
                let pr_num = lock(&self.state).scm.pr.as_ref().map(|p| p.number);
                let armed = lock(&self.state).scm.approve_armed;
                if let Some(num) = pr_num {
                    if armed == Some(num) {
                        lock(&self.state).scm.approve_armed = None;
                        self.scm_action("scm_review:approve", values, ui);
                    } else {
                        lock(&self.state).scm.approve_armed = Some(num);
                    }
                }
            }
            "scm_auto_pull" => {
                if let Some(repo) = lock(&self.state).scm.repo.clone() {
                    self.hub_job(
                        false,
                        "Pulling default branch…",
                        move || scm::auto_pull_default_branch(Path::new(&repo)),
                        |s, res| match res {
                            Ok(msg) => s.scm.message = Some((msg, false)),
                            Err(e) => s.scm.message = Some((e, true)),
                        },
                    );
                }
            }
            "scm_publish_repo" => {
                if let Some(repo) = lock(&self.state).scm.repo.clone() {
                    let name = Path::new(&repo).file_name().and_then(|n| n.to_str()).unwrap_or("repo").to_string();
                    self.hub_job(
                        false,
                        "Publishing repository…",
                        move || scm::publish_repo(Path::new(&repo), &name, true),
                        |s, res| match res {
                            Ok(msg) => s.scm.message = Some((if msg.trim().is_empty() { "Repository published.".into() } else { msg }, false)),
                            Err(e) => s.scm.message = Some((e, true)),
                        },
                    );
                }
            }
            "scm_stacks" => {
                if let Some(repo) = lock(&self.state).scm.repo.clone() {
                    self.hub_job(
                        false,
                        "Loading GitHub stacks…",
                        move || scm::list_github_stacks(Path::new(&repo)),
                        |s, res| match res {
                            Ok(stacks) => {
                                let count = stacks.len();
                                s.scm.stacks = stacks;
                                s.scm.message = Some((
                                    if count == 0 { "No stacked PR chains found.".into() } else { format!("Found {count} stacked PR chain(s).") },
                                    false,
                                ));
                            }
                            Err(e) => s.scm.message = Some((e, true)),
                        },
                    );
                }
            }
            // S15
            "scm_stack_merge" => {
                let Ok(root) = arg.parse::<u64>() else { return };
                let (repo, chain, armed) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.stacks.iter().find(|c| c.first().is_some_and(|b| b.number == root)).cloned(), s.scm.stack_armed)
                };
                let (Some(repo), Some(chain)) = (repo, chain) else { return };
                if armed != Some(root) {
                    lock(&self.state).scm.stack_armed = Some(root);
                    return;
                }
                lock(&self.state).scm.stack_armed = None;
                self.hub_job(
                    false,
                    &format!("Merging {} PRs…", chain.len()),
                    move || {
                        let merged = scm::merge_stack(Path::new(&repo), &chain);
                        (merged, scm::list_github_stacks(Path::new(&repo)))
                    },
                    |s, (merged, stacks)| {
                        if let Ok(stacks) = stacks {
                            s.scm.stacks = stacks;
                        }
                        s.scm.message = Some(match merged {
                            Ok(t) => (t, false),
                            Err(e) => (e, true),
                        });
                    },
                );
            }
            "scm_view_save" => {
                let name = value(values, "scm_view_name").trim().to_string();
                let search = value(values, "scm_pr_search").trim().to_string();
                let data = data_dir(&lock(&self.state));
                if let Some(data) = data {
                    match scm::save_view(&data, SavedView { name: name.clone(), search }) {
                        Ok(()) => {
                            let views = scm::load_views(&data);
                            let mut s = lock(&self.state);
                            s.scm.view = views.iter().position(|v| v.name == name).unwrap_or(0);
                            s.scm.views = views;
                            s.scm.message = Some((format!("Saved the view “{name}”."), false));
                        }
                        Err(e) => self.scm_message(e, true),
                    }
                    ui.set_value("scm_view_name", "");
                }
            }
            "scm_view_delete" => {
                let (data, name) = {
                    let s = lock(&self.state);
                    (data_dir(&s), s.scm.views.get(s.scm.view).map(|v| v.name.clone()))
                };
                if let (Some(data), Some(name)) = (data, name) {
                    if scm::builtin_views().iter().any(|b| b.name == name) {
                        self.scm_message("Built-in views stay.", true);
                    } else {
                        scm::delete_view(&data, &name);
                        let mut s = lock(&self.state);
                        s.scm.views = scm::load_views(&data);
                        s.scm.view = 0;
                    }
                }
            }
            // C4: one PR
            "scm_pr" => {
                if let Ok(n) = arg.parse::<u64>() {
                    {
                        let mut s = lock(&self.state);
                        s.scm.section = PrSection::Files;
                        s.scm.pr_file = None;
                        s.scm.guide = None;
                        s.scm.message = None;
                    }
                    self.scm_load_pr(n);
                }
            }
            "scm_pr_close" => {
                let mut s = lock(&self.state);
                s.scm.pr = None;
                s.scm.pr_diff = None;
                s.scm.drafts.clear();
                s.scm.guide = None;
                s.scm.message = None;
            }
            // S7: `scm_artifact:<run id>:<name>` into ~/Downloads.
            "scm_artifact" => {
                let Some((run, name)) = arg.split_once(':').and_then(|(r, n)| Some((r.parse::<u64>().ok()?, n.to_string()))) else { return };
                let (repo, number) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.pr.as_ref().map_or(0, |p| p.number))
                };
                let (Some(repo), Some(home)) = (repo, korupsi_plugin_sdk::home_dir()) else { return };
                let folder = Path::new(&repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
                let dest = home.join("Downloads").join(format!("{folder}-pr{number}-{}", name.replace(['/', '\\'], "_")));
                self.hub_job(
                    false,
                    &format!("Downloading {name}…"),
                    move || scm::download_artifact(Path::new(&repo), run, &name, &dest),
                    |s, r| match r {
                        Ok(dir) => s.scm.message = Some((format!("Downloaded to {}", dir.display()), false)),
                        Err(e) => s.scm.message = Some((e, true)),
                    },
                );
            }
            "scm_pr_section" => {
                if let Some(section) = PrSection::from_id(arg) {
                    lock(&self.state).scm.section = section;
                }
            }
            "scm_pr_file" => {
                let mut s = lock(&self.state);
                s.scm.pr_file = if s.scm.pr_file.as_deref() == Some(arg) { None } else { Some(arg.to_string()) };
            }
            "scm_pr_viewed" => {
                let (repo, node, now_viewed) = {
                    let mut s = lock(&self.state);
                    let repo = s.scm.repo.clone();
                    let Some(pr) = s.scm.pr.as_mut() else { return };
                    let Some(f) = pr.files.iter_mut().find(|f| f.path == arg) else { return };
                    // Shown at once; put back if GitHub refuses.
                    f.viewed = !f.viewed;
                    (repo, pr.node_id.clone(), f.viewed)
                };
                let Some(repo) = repo else { return };
                let path = arg.to_string();
                let shown = path.clone();
                self.hub_job(false, "Saving…", move || scm::set_viewed(Path::new(&repo), &node, &path, now_viewed), move |s, r| {
                    if let Err(e) = r {
                        if let Some(f) = s.scm.pr.as_mut().and_then(|pr| pr.files.iter_mut().find(|f| f.path == shown)) {
                            f.viewed = !now_viewed;
                        }
                        s.scm.message = Some((e, true));
                    }
                });
            }
            "scm_pr_reviewer" => {
                let who = value(values, "scm_reviewer").to_string();
                let (repo, n) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.pr.as_ref().map(|p| p.number))
                };
                if let (Some(repo), Some(n)) = (repo, n) {
                    ui.set_value("scm_reviewer", "");
                    self.hub_job(false, "Requesting review…", move || scm::request_reviewer(Path::new(&repo), n, &who), |s, r| {
                        s.scm.message = Some(match r {
                            Ok(t) => (t, false),
                            Err(e) => (e, true),
                        });
                    });
                }
            }
            "scm_pr_checkout" => {
                let (ws, n) = {
                    let s = lock(&self.state);
                    (s.workspace.clone(), s.scm.pr.as_ref().map(|p| p.number))
                };
                if let (Some(ws), Some(n)) = (ws, n) {
                    let config = crate::settings::worktree_config(Some(ws.as_str()));
                    self.hub_job(false, &format!("Checking out #{n}…"), move || scm::checkout_worktree(Path::new(&ws), &config, n), move |s, r| {
                        s.scm.message = Some(match r {
                            Ok(dir) => (format!("#{n} is checked out in {} (detached; your branch is untouched).", dir.display()), false),
                            Err(e) => (e, true),
                        });
                    });
                }
            }
            "scm_pr_chat" => {
                let pr = lock(&self.state).scm.pr.clone();
                if let Some(pr) = pr {
                    let prompt = format!(
                        "Help me review pull request #{} “{}” ({} → {}).\n{}\n\nRead its diff with `gh pr diff {}` and its discussion with `gh pr view {} --comments`, then summarize the change and its risks.",
                        pr.number, pr.title, pr.head, pr.base, pr.url, pr.number, pr.number
                    );
                    self.chat_about(Self::pr_item(&pr), prompt, ui);
                }
            }
            "scm_pr_watch" => {
                let n = lock(&self.state).scm.pr.as_ref().map(|p| p.number);
                if let Some(n) = n {
                    lock(&self.state).scm.open = false;
                    self.watch_command(&n.to_string());
                }
            }
            "scm_pr_link" => {
                let pr = lock(&self.state).scm.pr.clone();
                if let Some(pr) = pr {
                    self.link_here(Self::pr_item(&pr));
                }
            }
            "scm_draft_add" => {
                let line = value(values, "scm_draft_line").trim().parse::<u32>().ok().filter(|l| *l > 0);
                let body = value(values, "scm_draft_body").trim().to_string();
                let (Some(line), false) = (line, body.is_empty()) else {
                    self.scm_message("Type the line number and the comment.", true);
                    return;
                };
                let mut s = lock(&self.state);
                let (Some(path), Some(n), Some(repo), Some(data)) = (s.scm.pr_file.clone(), s.scm.pr.as_ref().map(|p| p.number), s.scm.repo.clone(), data_dir(&s)) else { return };
                s.scm.drafts.push(DraftComment { path, line, body });
                scm::save_drafts(&data, &repo, n, &s.scm.drafts);
                drop(s);
                ui.set_value("scm_draft_body", "");
                ui.set_value("scm_draft_line", "");
            }
            "scm_draft_remove" => {
                let mut s = lock(&self.state);
                if let Ok(i) = arg.parse::<usize>() {
                    if i < s.scm.drafts.len() {
                        s.scm.drafts.remove(i);
                    }
                }
                if let (Some(n), Some(repo), Some(data)) = (s.scm.pr.as_ref().map(|p| p.number), s.scm.repo.clone(), data_dir(&s)) {
                    scm::save_drafts(&data, &repo, n, &s.scm.drafts);
                }
            }
            "scm_review" => {
                let Some(event) = ReviewEvent::parse(arg) else { return ui.skip_render() };
                let body = value(values, "scm_review_body").to_string();
                let (repo, pr, drafts, data) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.pr.clone(), s.scm.drafts.clone(), data_dir(&s))
                };
                let (Some(repo), Some(pr)) = (repo, pr) else { return };
                self.hub_job(
                    false,
                    "Sending the review…",
                    {
                        let repo = repo.clone();
                        let pr = pr.clone();
                        move || scm::submit_review(Path::new(&repo), &pr, event, &body, &drafts)
                    },
                    move |s, r| match r {
                        Ok(t) => {
                            s.scm.drafts.clear();
                            if let Some(data) = data {
                                scm::save_drafts(&data, &repo, pr.number, &[]);
                            }
                            s.scm.message = Some((t, false));
                        }
                        Err(e) => s.scm.message = Some((e, true)),
                    },
                );
                ui.set_value("scm_review_body", "");
            }
            // C5
            "scm_guide" | "scm_guide_again" => {
                let (repo, pr, data) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.pr.clone(), data_dir(&s))
                };
                let install = lock(&self.install).clone();
                let (Some(repo), Some(pr)) = (repo, pr) else { return };
                // Without Claude Code, the text generator reads the diff (C5).
                let (config, env) = crate::textgen_env(&self.state, &self.install);
                let fallback = install.is_none() || lock(&self.state).engine != crate::agent::kind::EngineKind::Claude && config.provider != crate::textgen::Provider::Claude;
                lock(&self.state).scm.section = PrSection::Guide;
                let who = if fallback { "The text generator is reading the diff for a guide…" } else { "Claude is reading the PR for a guide (a minute or two)…" };
                self.hub_job(
                    false,
                    who,
                    move || {
                        let guide = match install.filter(|_| !fallback) {
                            Some(install) => review_guide::generate(&install, Path::new(&repo), &pr, None),
                            None => scm::pr_diff(Path::new(&repo), pr.number).and_then(|diff| review_guide::generate_from_diff(&config, &env, &pr, &diff)),
                        };
                        if let (Ok(g), Some(d)) = (&guide, data.as_deref()) {
                            review_guide::save(d, &repo, g);
                        }
                        guide
                    },
                    |s, g| match g {
                        Ok(g) => s.scm.guide = Some(g),
                        Err(e) => s.scm.message = Some((e, true)),
                    },
                );
            }
            // C9
            "scm_issues_connect" => {
                let mut s = lock(&self.state);
                s.scm.connect_open = !s.scm.connect_open;
            }
            "scm_issues_save" => {
                let provider = Provider::from_id(value(values, "scm_issue_provider")).unwrap_or(lock(&self.state).scm.binding.provider);
                let binding = Binding {
                    provider,
                    team: value(values, "scm_issue_team").trim().to_string(),
                    site: value(values, "scm_issue_site").trim().trim_end_matches('/').to_string(),
                    email: value(values, "scm_issue_email").trim().to_string(),
                };
                let key = value(values, "scm_issue_key").trim().to_string();
                let (data, ws) = {
                    let s = lock(&self.state);
                    (data_dir(&s), s.workspace.clone())
                };
                let (Some(data), Some(ws)) = (data, ws) else { return };
                let mut result = issues::save_binding(&data, &ws, &binding);
                if result.is_ok() && !key.is_empty() {
                    result = issues::set_key(&data, provider, &key);
                }
                ui.set_value("scm_issue_key", "");
                match result {
                    Ok(()) => {
                        {
                            let mut s = lock(&self.state);
                            s.scm.binding = binding;
                            s.scm.connect_open = false;
                            s.scm.message = Some((format!("Issues come from {} now.", provider.label()), false));
                        }
                        self.scm_load_issues();
                    }
                    Err(e) => self.scm_message(e, true),
                }
            }
            "scm_issues_refresh" => {
                let search = value(values, "scm_issue_search").trim().to_string();
                let (repo, binding, data) = {
                    let s = lock(&self.state);
                    (s.scm.repo.clone(), s.scm.binding.clone(), data_dir(&s))
                };
                if let Some(repo) = repo {
                    self.scm_search_issues(repo, binding, data, search);
                }
            }
            "scm_issue_chat" | "scm_issue_link" => {
                let picked = {
                    let s = lock(&self.state);
                    arg.parse::<usize>().ok().and_then(|n| s.scm.issues.get(n).cloned()).map(|i| (Self::issue_item(&s.scm.binding, &i), i))
                };
                let Some((item, issue)) = picked else { return ui.skip_render() };
                if name == "scm_issue_chat" {
                    self.chat_about(item, issue.prompt(), ui);
                } else {
                    self.link_here(item);
                }
            }
            // C10
            "scm_unlink" => {
                let id = lock(&self.state).session_id.clone();
                if let Some(id) = id {
                    let url = arg.to_string();
                    crate::update_meta(&self.tabs, |m| m.unlink(&id, &url));
                }
            }
            "scm_link_add" => {
                let url = value(values, "scm_link_url").trim().to_string();
                match crate::scm_view::item_from_url(&url) {
                    Some(item) => {
                        ui.set_value("scm_link_url", "");
                        self.link_here(item);
                    }
                    None => self.scm_message("That isn't a GitHub/GitLab PR or issue, a Linear issue or a Jira issue URL.", true),
                }
            }
            _ => ui.skip_render(),
        }
    }

    // ── Automations ─────────────────────────────────────────────────────

    pub(crate) fn open_automation(&mut self, tab: crate::automation_view::Tab) {
        let mut s = lock(&self.state);
        close_pages(&mut s);
        s.scm.open = false;
        s.automation.open = true;
        s.automation.tab = tab;
        s.automation.message = None;
        Self::reload_automation(&mut s);
    }

    fn reload_automation(s: &mut State) {
        let Some(data) = data_dir(s) else { return };
        s.automation.hooks = hooks::Store::load(&data);
        s.automation.runs = durable::Store::new(&data).list();
        s.automation.server = hub::server_state();
        s.automation.max_concurrent = hub::max_concurrent(&data);
        s.automation.rules = worktree_cleanup::load(&data);
        s.automation.workflows = agent_runtime::workflow::discover_workflows(s.workspace.as_deref().map(Path::new))
            .into_iter()
            .map(|w| (w.name, w.description, w.version))
            .collect();
    }

    fn auto_message(&self, text: impl Into<String>, error: bool) {
        lock(&self.state).automation.message = Some((text.into(), error));
    }

    /// Changes `webhooks.json` (under its lock), then shows it again.
    fn edit_hooks(&self, f: impl FnOnce(&mut hooks::Store, &Path) -> Result<String, String>) {
        let Some(data) = data_dir(&lock(&self.state)) else { return };
        let result = {
            let _file = lock(&hub::HOOKS_FILE);
            let mut store = hooks::Store::load(&data);
            let r = f(&mut store, &data);
            if r.is_ok() {
                if let Err(e) = store.save(&data) {
                    Err(e)
                } else {
                    r
                }
            } else {
                r
            }
        };
        let mut s = lock(&self.state);
        Self::reload_automation(&mut s);
        s.automation.message = Some(match result {
            Ok(t) if t.is_empty() => return,
            Ok(t) => (t, false),
            Err(e) => (e, true),
        });
    }

    /// Changes run `id` on disk unless it is at work here.
    fn edit_run(&self, id: &str, f: impl FnOnce(&mut durable::RunRecord) -> Result<String, String>) {
        let Some(data) = data_dir(&lock(&self.state)) else { return };
        let store = durable::Store::new(&data);
        let result = match store.load(id) {
            Some(mut run) => f(&mut run).and_then(|t| store.save(&run).map(|_| t)),
            None => Err("That run is gone.".into()),
        };
        let mut s = lock(&self.state);
        Self::reload_automation(&mut s);
        s.automation.message = Some(match result {
            Ok(t) => (t, false),
            Err(e) => (e, true),
        });
    }

    pub(crate) fn auto_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        use crate::automation_view::Tab as AutoTab;
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "auto_open" => self.open_automation(AutoTab::from_id(arg).unwrap_or_default()),
            "auto_close" => lock(&self.state).automation.open = false,
            "auto_refresh" => Self::reload_automation(&mut lock(&self.state)),
            "auto_tab" => {
                if let Some(tab) = AutoTab::from_id(arg) {
                    let mut s = lock(&self.state);
                    s.automation.tab = tab;
                    s.automation.message = None;
                }
            }
            "auto_banner_dismiss" => lock(&self.state).automation.banner = None,
            // E3/E4
            "auto_hook_create" => {
                let name = value(values, "auto_hook_name").to_string();
                let workflow = value(values, "auto_hook_workflow").trim().to_string();
                let template = value(values, "auto_hook_template").to_string();
                let (ws, engine) = {
                    let s = lock(&self.state);
                    (s.workspace.clone().unwrap_or_default(), s.engine.id().to_string())
                };
                let target = if workflow.is_empty() { Target::Prompt(template) } else { Target::Workflow { name: workflow, input: template } };
                let mut banner = None;
                self.edit_hooks(|store, _| {
                    let (hook, secret) = hooks::new_hook(&name, target, &ws, &engine, durable::now_secs());
                    banner = Some(hooks::secret_banner(&hook, &secret));
                    let made = format!("Made the webhook “{}”.", hook.name);
                    store.hooks.push(hook);
                    Ok(made)
                });
                lock(&self.state).automation.banner = banner;
                for field in ["auto_hook_name", "auto_hook_workflow", "auto_hook_template"] {
                    ui.set_value(field, "");
                }
            }
            "auto_hook_toggle" => self.edit_hooks(|store, _| {
                let h = store.hooks.iter_mut().find(|h| h.id == arg).ok_or("No such webhook.")?;
                h.enabled = !h.enabled;
                Ok(String::new())
            }),
            "auto_hook_rotate" => {
                let mut banner = None;
                self.edit_hooks(|store, _| {
                    let h = store.hooks.iter_mut().find(|h| h.id == arg).ok_or("No such webhook.")?;
                    let secret = hooks::rotate(h);
                    banner = Some(hooks::secret_banner(h, &secret));
                    Ok("New secret made: the old one no longer works.".into())
                });
                if banner.is_some() {
                    lock(&self.state).automation.banner = banner;
                }
            }
            "auto_hook_delete" => self.edit_hooks(|store, data| {
                store.hooks.retain(|h| h.id != arg);
                let _ = korupsi_vault::Vault::open(data, hooks::VAULT_SCOPE).delete(&hooks::hmac_secret_name(arg));
                Ok("Deleted the webhook.".into())
            }),
            "auto_hook_save" => {
                let field = |k: &str| value(values, &format!("auto_{k}_{arg}")).to_string();
                let (events, filter, dedupe, coalesce, gh_secret, template) = (field("events"), field("filter"), field("dedupe"), field("coalesce"), field("ghsecret"), field("template"));
                self.edit_hooks(|store, data| {
                    let h = store.hooks.iter_mut().find(|h| h.id == arg).ok_or("No such webhook.")?;
                    h.events = events.split([',', ' ']).map(str::trim).filter(|e| !e.is_empty()).map(String::from).collect();
                    h.filter = filter.trim().to_string();
                    h.dedupe = dedupe.trim().to_string();
                    h.coalesce_secs = coalesce.trim().parse::<u64>().map_err(|_| "Coalesce is a number of seconds.")?.min(3600);
                    match &mut h.target {
                        Target::Prompt(t) => *t = template,
                        Target::Workflow { input, .. } => *input = template,
                    }
                    let vault = korupsi_vault::Vault::open(data, hooks::VAULT_SCOPE);
                    match gh_secret.trim() {
                        "" => {}
                        "-" => {
                            let _ = vault.delete(&hooks::hmac_secret_name(&h.id));
                            h.github_hmac = false;
                        }
                        secret => {
                            vault.set(&hooks::hmac_secret_name(&h.id), secret)?;
                            h.github_hmac = true;
                        }
                    }
                    Ok(format!("Saved “{}”.", h.name))
                });
                ui.set_value(&format!("auto_ghsecret_{arg}"), "");
            }
            "auto_deliveries_clear" => self.edit_hooks(|store, _| {
                store.deliveries.clear();
                Ok(String::new())
            }),
            // E5
            "auto_wf_start" => {
                let input = value(values, "auto_wf_input").to_string();
                let (data, ws) = {
                    let s = lock(&self.state);
                    (data_dir(&s), s.workspace.clone().unwrap_or_default())
                };
                let Some(data) = data else { return };
                let r = hub::start_run(&data, arg, &input, "manual", &ws);
                ui.set_value("auto_wf_input", "");
                let mut s = lock(&self.state);
                Self::reload_automation(&mut s);
                s.automation.message = Some(match r {
                    Ok(_) => (format!("Queued “{arg}”: it starts within seconds."), false),
                    Err(e) => (e, true),
                });
            }
            "auto_wf_max" => {
                let data = data_dir(&lock(&self.state));
                if let (Ok(n), Some(data)) = (arg.parse::<usize>(), data) {
                    hub::set_max_concurrent(&data, n);
                    lock(&self.state).automation.max_concurrent = hub::max_concurrent(&data);
                }
            }
            "auto_run_answer" => {
                let (id, choice) = match arg.rsplit_once(':') {
                    Some((id, c)) if c == "approve" || c == "reject" => (id, Some(c)),
                    _ => (arg, None),
                };
                let answer = match choice {
                    Some("approve") => APPROVE.to_string(),
                    Some(_) => "reject".to_string(),
                    None => value(values, &format!("auto_answer_{id}")).trim().to_string(),
                };
                if answer.is_empty() {
                    self.auto_message("Write an answer first.", true);
                    return;
                }
                self.edit_run(id, |run| if run.answer(&answer) { Ok(format!("Answered: “{}” goes on.", run.spec.name)) } else { Err("It no longer waits for an answer.".into()) });
                ui.set_value(&format!("auto_answer_{id}"), "");
            }
            "auto_run_cancel" => {
                if hub::stop_run(arg) {
                    self.auto_message("Stopping after the current step…", false);
                } else {
                    self.edit_run(arg, |run| {
                        run.cancel();
                        Ok("Cancelled.".into())
                    });
                }
            }
            "auto_run_retry" => {
                if hub::is_running(arg) {
                    return ui.skip_render();
                }
                self.edit_run(arg, |run| {
                    run.retry_now();
                    Ok("Queued again from its last saved step.".into())
                });
            }
            "auto_run_delete" => {
                let data = data_dir(&lock(&self.state));
                if let Some(data) = data {
                    if !hub::is_running(arg) {
                        durable::Store::new(&data).remove(arg);
                    }
                }
                Self::reload_automation(&mut lock(&self.state));
            }
            // D3
            "auto_cleanup_auto" | "auto_cleanup_pr" | "auto_cleanup_idle" => {
                let mut s = lock(&self.state);
                let Some(data) = data_dir(&s) else { return };
                let r = &mut s.automation.rules;
                match name {
                    "auto_cleanup_auto" => r.auto = !r.auto,
                    "auto_cleanup_pr" => r.pr_merged = !r.pr_merged,
                    _ => r.idle_days = arg.parse().unwrap_or(r.idle_days),
                }
                worktree_cleanup::save(&data, r);
            }
            "auto_cleanup_scan" | "auto_cleanup_delete" => {
                let (ws, bases, fallback, rules) = {
                    let s = lock(&self.state);
                    (s.workspace.clone(), s.meta.bases.clone(), s.git_branch.clone(), s.automation.rules.clone())
                };
                let Some(ws) = ws else {
                    self.auto_message("Open a folder first.", true);
                    return;
                };
                let open: Vec<String> = self.tabs.all().iter().filter_map(|c| lock(&c.state).worktree_dir()).collect();
                let config = crate::settings::worktree_config(Some(ws.as_str()));
                let delete = name == "auto_cleanup_delete";
                let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
                self.hub_job(
                    true,
                    if delete { "Deleting done worktrees…" } else { "Checking worktrees…" },
                    move || {
                        let now = durable::now_secs();
                        let report = worktree_cleanup::assess(Path::new(&ws), &config, &rules, &bases, fallback.as_deref(), &open, now);
                        if !delete {
                            return (report, Vec::new());
                        }
                        let done = worktree_cleanup::delete(Path::new(&ws), &report);
                        // Its own worker: the sidebar's list without the removed ones.
                        crate::refresh_worktrees(&tabs, &renderer);
                        (worktree_cleanup::assess(Path::new(&ws), &config, &rules, &bases, fallback.as_deref(), &open, now), done)
                    },
                    move |s, (report, done)| {
                        s.automation.report = report;
                        s.automation.report_loaded = true;
                        if !done.is_empty() {
                            let failed: Vec<String> = done.iter().filter_map(|r| r.as_ref().err().cloned()).collect();
                            let ok = done.len() - failed.len();
                            s.automation.message = Some(if failed.is_empty() {
                                (format!("Deleted {ok} worktree{}.", if ok == 1 { "" } else { "s" }), false)
                            } else {
                                (format!("Deleted {ok}; {} couldn't go: {}", failed.len(), failed.join(" ")), true)
                            });
                            s.push(ItemKind::Notice { text: format!("Worktree cleanup deleted {ok} worktree{}.", if ok == 1 { "" } else { "s" }), is_error: false });
                        }
                    },
                );
            }
            _ => ui.skip_render(),
        }
    }

    /// `/guest` (a link), `/guest stop`, `/guest allow <id|all>`, `/guest
    /// deny <id|all>`. An allowed message comes back as what
    /// to send into the chat.
    pub(crate) fn guest_command(&mut self, args: &[String]) -> Option<String> {
        use makelar_daemon::share;
        let dir = makelar_daemon::protocol::default_daemon_dir();
        let now = makelar_daemon::protocol::now_secs();
        let (session, transcript, title) = {
            let s = lock(&self.state);
            let id = s.session_id.clone();
            let path = id.as_deref().and_then(|id| s.sessions.iter().find(|x| x.id == id)).map(|x| x.path.to_string_lossy().into_owned());
            (id, path, s.conversation_title())
        };
        let say = |state: &Arc<Mutex<State>>, text: String, is_error: bool| {
            lock(state).push(ItemKind::Notice { text, is_error });
        };
        let Some(session) = session else {
            say(&self.state, "Send a message first: a guest link shows a chat.".into(), true);
            return None;
        };
        let verb = args.first().map(String::as_str).unwrap_or("");
        let pick = args.get(1).cloned().unwrap_or_default();
        match verb {
            "" => {
                let Some(transcript) = transcript else {
                    say(&self.state, "This chat's transcript isn't saved yet: try again after its first reply.".into(), true);
                    return None;
                };
                match share::create_guest(&dir, &session, &transcript, &title, now) {
                    Ok(g) => {
                        let base = std::fs::read_to_string(dir.join(makelar_daemon::web::WEB_FILE)).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| v["url"].as_str().map(String::from));
                        let text = match base {
                            Some(base) => format!("Guest link (read-only, live, for 24 hours): {base}/guest/{} — their messages wait for you here. `/guest stop` ends it.", g.token),
                            None => format!(
                                "Guest link made, but the daemon's web server isn't running: start it with `makelar-daemon start --web 0.0.0.0:7878`, then share http://<this computer>:7878/guest/{} . `/guest stop` ends it.",
                                g.token
                            ),
                        };
                        say(&self.state, text, false);
                    }
                    Err(e) => say(&self.state, format!("Couldn't make a guest link: {e}"), true),
                }
                None
            }
            "stop" => {
                let gone = share::update_guests(&dir, now, |list| {
                    let before = list.len();
                    list.retain(|g| g.session_id != session);
                    before != list.len()
                });
                say(&self.state, if gone == Ok(true) { "Guest link stopped.".into() } else { "This chat has no guest link.".into() }, false);
                None
            }
            "allow" | "deny" => {
                let taken = share::update_guests(&dir, now, |list| {
                    let Some(g) = list.iter_mut().find(|g| g.session_id == session) else { return Vec::new() };
                    let ids: Vec<String> = g.pending.iter().map(|m| m.id.clone()).filter(|id| pick == "all" || *id == pick).collect();
                    ids.iter().filter_map(|id| if verb == "allow" { g.approve_message(id) } else { g.reject_message(id).then(|| share::GuestMessage { id: id.clone(), author: String::new(), text: String::new() }) }).collect::<Vec<_>>()
                });
                match taken {
                    Ok(list) if list.is_empty() => {
                        say(&self.state, format!("No guest message “{pick}” is waiting."), true);
                        None
                    }
                    Ok(list) if verb == "deny" => {
                        say(&self.state, format!("Declined {} guest message(s).", list.len()), false);
                        None
                    }
                    Ok(list) => Some(list.iter().map(|m| format!("[Guest {}] {}", m.author, m.text)).collect::<Vec<_>>().join("\n\n")),
                    Err(e) => {
                        say(&self.state, e, true);
                        None
                    }
                }
            }
            _ => {
                say(&self.state, "Use /guest, /guest stop, /guest allow <id|all> or /guest deny <id|all>.".into(), true);
                None
            }
        }
    }

    /// The Devices page: `devices_open` (and Refresh),
    /// `devices_close`, `devices_on|off|shot|url:<n>`; each on a worker.
    pub(crate) fn devices_action(&mut self, action: &str, values: &Values) {
        use crate::devices;
        use crate::state::DevicesPage;
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        if name == "devices_close" {
            lock(&self.state).devices = None;
            return;
        }
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        let busy = |what: &str| {
            let mut s = lock(&state);
            let page = s.devices.get_or_insert_with(DevicesPage::default);
            page.busy = Some(what.to_string());
            page.message = None;
        };
        let finish = move |state: &Arc<Mutex<State>>, msg: Option<(String, bool)>| {
            let (list, missing) = devices::list();
            let mut s = lock(state);
            let page = s.devices.get_or_insert_with(DevicesPage::default);
            page.list = list;
            page.missing = missing;
            page.busy = None;
            page.message = msg;
        };
        if name == "devices_open" {
            {
                let mut s = lock(&state);
                s.settings_open = false;
                s.history_open = false;
                s.usage_open = false;
                s.diagnostics = None;
            }
            busy("Looking for devices…");
            std::thread::spawn(move || {
                finish(&state, None);
                renderer.mark(Change::Full);
            });
            return;
        }
        let Some(device) = arg.parse::<usize>().ok().and_then(|i| lock(&state).devices.as_ref()?.list.get(i).cloned()) else { return };
        let url = value(values, "devices_url").trim().to_string();
        let shots = data_dir(&lock(&state)).map(|d| d.join("devices"));
        let name = name.to_owned();
        busy(&format!("{}…", device.name));
        std::thread::spawn(move || {
            let msg = match name.as_str() {
                "devices_on" | "devices_off" => devices::power(&device, name == "devices_on"),
                "devices_url" if url.is_empty() => Err("Type the URL to open first.".into()),
                "devices_url" => devices::open_url(&device, &url),
                "devices_shot" => match shots.ok_or_else(|| "No data folder.".to_string()).and_then(|dir| devices::screenshot(&device, &dir)) {
                    Ok(path) => {
                        // Attached to the next message.
                        let p = path.to_string_lossy().into_owned();
                        let mut s = lock(&state);
                        if s.caps.images {
                            s.pending_images.push(p);
                            Ok(format!("{}'s screen is attached to your next message.", device.name))
                        } else {
                            s.pending_files.push(p.clone());
                            Ok(format!("Saved {p}; it goes with your next message."))
                        }
                    }
                    Err(e) => Err(e),
                },
                _ => return,
            };
            finish(&state, Some(match msg {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            }));
            renderer.mark(Change::Full);
        });
    }

    /// `/ssh user@host`, `/ssh stop user@host`, `/ssh` (the list):
    /// on a worker, each step said in the chat.
    fn ssh_command(&mut self, args: &str) {
        let dir = makelar_daemon::protocol::default_daemon_dir();
        let words: Vec<&str> = args.split_whitespace().collect();
        let say = |state: &Arc<Mutex<State>>, text: String, is_error: bool| {
            lock(state).push(ItemKind::Notice { text, is_error });
        };
        match words.as_slice() {
            [] => {
                let list = makelar_daemon::ssh::list(&dir);
                let text = if list.is_empty() {
                    "No SSH environments: `/ssh user@host` sets one up (your SSH key must log in without a password).".into()
                } else {
                    list.iter().map(|e| format!("- {} (tunnel on port {})", e.host, e.local_port)).collect::<Vec<_>>().join("\n")
                };
                say(&self.state, text, false);
            }
            ["stop", host] => match makelar_daemon::ssh::stop(&dir, host) {
                Ok(e) => say(&self.state, format!("Closed the tunnel to {}; its daemon keeps running there.", e.host), false),
                Err(e) => say(&self.state, e, true),
            },
            [host] => {
                let (state, renderer, host) = (self.state.clone(), self.renderer.clone(), host.to_string());
                std::thread::spawn(move || {
                    let step = |t: &str| {
                        lock(&state).push(ItemKind::Notice { text: t.to_owned(), is_error: false });
                        renderer.mark(Change::Full);
                    };
                    let done = makelar_daemon::ssh::bootstrap(&dir, &host, &step);
                    let (text, is_error) = match done {
                        Ok(e) => (format!("{} is ready: new Claude Code sessions get its threads as the MCP server `makelar-{}` (thread_list, thread_launch…).", e.host, crate::ssh_server_name(&e.host)), false),
                        Err(e) => (e, true),
                    };
                    lock(&state).push(ItemKind::Notice { text, is_error });
                    renderer.mark(Change::Full);
                });
            }
            _ => say(&self.state, "Use /ssh user@host, /ssh stop user@host, or /ssh for the list.".into(), true),
        }
    }

    /// `/add-folder <path>`: another folder of this project.
    /// `/trust-layout [off]`: approves the project's
    /// worktree-layout commands, exactly as written now, on this computer.
    /// Only a person sends it: an agent can't approve them.
    /// `/tools …`: this chat's MCP servers and skills.
    fn tools_command(&mut self, args: &str) {
        use crate::tool_overrides::{self as tools, Command};
        let cmd = tools::parse(args);
        if let Command::Bad(e) = &cmd {
            lock(&self.state).push(ItemKind::Notice { text: e.clone(), is_error: true });
            return;
        }
        let (mut off, sid, ws) = {
            let s = lock(&self.state);
            (s.chat_tools_off(), s.session_id.clone(), s.workspace.clone())
        };
        let changed = tools::apply(&mut off, &cmd);
        if changed {
            lock(&self.state).tools_off = off.clone();
            if let Some(id) = sid {
                let kept = off.clone();
                crate::update_meta(&self.tabs, |m| {
                    if kept.is_empty() {
                        m.tools_off.remove(&id);
                    } else {
                        m.tools_off.insert(id, kept);
                    }
                });
            }
            // The engine starts again (resuming the chat) with the new set.
            if !lock(&self.state).running {
                lock(&self.session).take();
            }
        }
        let servers: Vec<String> = crate::mcp::list_servers(ws.as_deref().map(Path::new)).into_iter().map(|s| s.name).collect();
        lock(&self.state).push(ItemKind::Notice { text: tools::describe(&off, &servers), is_error: false });
    }

    fn trust_layout(&mut self, arg: &str) {
        let ws = lock(&self.state).workspace.clone();
        let Some(ws) = ws else { return };
        let root = crate::worktree::main_root(Path::new(&ws));
        let allow = arg != "off";
        let text = match crate::worktree::approve_layout(&crate::worktree::approvals_file(), &root, allow) {
            Err(e) => Err(format!("Couldn't save the approval: {e}")),
            Ok(cmds) if cmds.is_empty() => Err("This project has no worktree-layout create/remove script (`.korupsi/worktree-layout.json`).".into()),
            Ok(cmds) => {
                let list = cmds.iter().map(|(k, c)| format!("- {k}: `{c}`")).collect::<Vec<_>>().join("\n");
                Ok(if allow {
                    format!("Approved on this computer; they run when worktrees are made or removed. A changed command needs approving again.\n{list}")
                } else {
                    format!("Withdrawn: these won't run until approved again.\n{list}")
                })
            }
        };
        match text {
            Ok(t) => lock(&self.state).push(ItemKind::Notice { text: t, is_error: false }),
            Err(e) => lock(&self.state).push(ItemKind::Notice { text: e, is_error: true }),
        };
    }

    fn add_folder(&mut self, path: &str) {
        let (data, ws) = {
            let s = lock(&self.state);
            (data_dir(&s), s.workspace.clone())
        };
        let (Some(data), Some(ws)) = (data, ws) else { return };
        let path = path.trim_matches(['"', '\'']);
        let expanded = match (path.strip_prefix("~/"), korupsi_plugin_sdk::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(path),
        };
        let full = korupsi_plugin_sdk::dirs::canonicalize(&expanded).unwrap_or(expanded);
        let text = if path.is_empty() || !full.is_dir() {
            Err(format!("No folder at “{path}”: `/add-folder ~/code/api`."))
        } else {
            let mut projects = crate::projects::Projects::load(&data);
            projects.add_folder(&ws);
            let name = projects.of_folder(&ws).map(|p| p.name.clone()).unwrap_or_default();
            let full = full.to_string_lossy().into_owned();
            if projects.add_project_folder(&name, &full) {
                projects.save(&data);
                Ok(format!("{full} is part of {name} now: the agent can reach it from the next session on (Claude Code gets it as --add-dir)."))
            } else {
                Err(format!("{full} already belongs to a project."))
            }
        };
        match text {
            Ok(t) => lock(&self.state).push(ItemKind::Notice { text: t, is_error: false }),
            Err(e) => lock(&self.state).push(ItemKind::Notice { text: e, is_error: true }),
        };
        crate::refresh_sessions(&self.state, &self.tabs);
    }

    /// `/watch [#n | url] [no-fix] [no-merge] [no-archive]`, `/watch off`:
    /// this chat babysits a pull request (its branch's when
    /// none is named) until it is merged or closed.
    pub(crate) fn watch_command(&mut self, args: &str) {
        let words: Vec<&str> = args.split_whitespace().collect();
        let (data, session, dir, ws) = {
            let s = lock(&self.state);
            (data_dir(&s), s.session_id.clone(), s.worktree_dir().or_else(|| s.session_cwd.clone()).or_else(|| s.workspace.clone()), s.workspace.clone())
        };
        let (Some(data), Some(dir)) = (data, dir) else { return };
        let say = |state: &Arc<Mutex<State>>, text: String, is_error: bool| {
            lock(state).push(ItemKind::Notice { text, is_error });
        };
        let Some(session) = session else {
            return say(&self.state, "Send a message first: a watch belongs to a chat.".into(), true);
        };
        if words.first() == Some(&"off") {
            let text = if crate::pr_watch::remove(&data, &session) { "Stopped watching this chat's pull request." } else { "This chat isn't watching a pull request." };
            crate::show_watched(&self.tabs, &crate::pr_watch::load(&data));
            return say(&self.state, text.into(), false);
        }
        let number = words.iter().find_map(|w| w.trim_start_matches('#').parse::<u64>().ok().or_else(|| scm::parse_pr_url(w)));
        let has = |flag: &str| words.iter().any(|w| w.trim_start_matches('-') == flag);
        let (auto_fix, merge_when_ready, auto_archive) = (!has("no-fix"), !has("no-merge"), !has("no-archive"));
        let (state, renderer, tabs) = (self.state.clone(), self.renderer.clone(), self.tabs.clone());
        say(&state, "Looking up the pull request…".into(), false);
        std::thread::spawn(move || {
            let path = Path::new(&dir);
            let found = match number {
                Some(n) => scm::pr_detail(path, Some(n)).map(|p| (p.number, p.title, p.url)),
                None => crate::worktree::pr_status(path).map(|p| (p.number, p.title, p.url)).ok_or_else(|| "This chat's branch has no open pull request: name one, `/watch 123`.".to_string()),
            };
            let text = match found.and_then(|(number, title, url)| crate::pr_watch::fetch(path, number).map(|st| (number, title, url, st))) {
                Ok((number, title, url, st)) => {
                    // Comments already there aren't news.
                    let watch = crate::pr_watch::Watch {
                        session,
                        workspace: ws.unwrap_or_default(),
                        dir: dir.clone(),
                        number,
                        title: title.clone(),
                        url,
                        auto_fix,
                        merge_when_ready,
                        auto_archive,
                        seen_comments: st.trusted.len(),
                        ..Default::default()
                    };
                    crate::pr_watch::add(&data, watch);
                    crate::show_watched(&tabs, &crate::pr_watch::load(&data));
                    let what: Vec<&str> = [(auto_fix, "fixes failing CI and review comments"), (merge_when_ready, "turns on auto-merge"), (auto_archive, "archives this chat once it's merged")]
                        .into_iter()
                        .filter_map(|(on, t)| on.then_some(t))
                        .collect();
                    Ok(format!("Watching #{number} “{title}”{}. `/watch off` stops.", if what.is_empty() { String::new() } else { format!(": {}", what.join(", ")) }))
                }
                Err(e) => Err(e),
            };
            match text {
                Ok(t) => say(&state, t, false),
                Err(e) => say(&state, e, true),
            }
            renderer.mark(Change::Full);
        });
    }

    /// `/triage [what went wrong]`: a new chat with the playbook
    /// and this machine's facts.
    fn triage(&mut self, described: &str) {
        let (data, facts) = {
            let s = lock(&self.state);
            let Some(data) = data_dir(&s) else { return };
            let log = crate::extras::log_path(&data);
            let mut procs: Vec<(String, u64)> = crate::diagnostics::processes().into_iter().map(|p| (p.command, p.rss_kb / 1024)).collect();
            procs.sort_by_key(|p| std::cmp::Reverse(p.1));
            let facts = crate::triage::Facts {
                plugin_version: env!("CARGO_PKG_VERSION").into(),
                os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
                data_dir: data.to_string_lossy().into(),
                log: log.to_string_lossy().into(),
                workspace: s.workspace.clone(),
                engines: s.offered_engines().into_iter().map(|k| {
                    let st = s.engine_status(k);
                    (k.label().to_string(), st.ready, st.detail)
                }).collect(),
                errors: crate::diagnostics::recent_errors(&log, 20),
                processes: procs,
            };
            (data, facts)
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        match crate::triage::prepare(&data, &facts, now) {
            Ok(dir) => {
                let tab = lock(&self.state).for_new_tab();
                if self.open_tab(tab) {
                    let mut ui = Ui::default();
                    self.send(crate::triage::prompt(&dir, described), &mut ui);
                }
            }
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice { text: format!("Couldn't start the triage: {e}"), is_error: true });
            }
        }
    }

    /// Slash commands of the hub: `/scm`, `/pr`, `/issues`, `/automations`,
    /// `/webhooks`, `/workflows`, `/cleanup`. True if `text` was one.
    pub(crate) fn hub_command(&mut self, text: &str) -> bool {
        use crate::automation_view::Tab as AutoTab;
        let cmd = text.split_whitespace().next().unwrap_or_default();
        match cmd {
            "/scm" | "/diff" => self.open_scm(Tab::Changes),
            "/pr" | "/prs" => self.open_scm(Tab::PullRequests),
            "/issues" => self.open_scm(Tab::Issues),
            "/linked" => self.open_scm(Tab::Linked),
            "/automations" | "/webhooks" => self.open_automation(AutoTab::Webhooks),
            "/workflows" | "/inbox" => self.open_automation(AutoTab::Workflows),
            "/cleanup" => self.open_automation(AutoTab::Cleanup),
            "/handoff" => self.handoff_export(),
            "/welcome" | "/setup" => self.open_welcome(),
            "/diagnostics" => self.open_diagnostics(),
            "/acp" | "/registry" => self.open_acp_registry(),
            "/devices" | "/simulator" => self.devices_action("devices_open", &Values::new()),
            "/ssh" => self.ssh_command(text.trim().strip_prefix("/ssh").unwrap_or_default().trim()),
            "/add-folder" => self.add_folder(text.trim().strip_prefix("/add-folder").unwrap_or_default().trim()),
            "/watch" => self.watch_command(text.trim().strip_prefix("/watch").unwrap_or_default()),
            "/triage" => self.triage(text.trim().strip_prefix("/triage").unwrap_or_default()),
            "/trust-layout" => self.trust_layout(text.trim().strip_prefix("/trust-layout").unwrap_or_default().trim()),
            "/fork" => self.fork_last_reply(),
            "/merge" => self.merge_back(),
            "/tools" => self.tools_command(text.trim().strip_prefix("/tools").unwrap_or_default()),
            "/fanout" => self.fan_out(text.trim().strip_prefix("/fanout").unwrap_or_default()),
            "/link" | "/unlink" => self.link_command(cmd == "/unlink", text.split_whitespace().skip(1).collect()),
            _ => return false,
        }
        true
    }
}

/// The hub's slash commands, for the composer's `/` menu.
pub const COMMANDS: &[(&str, &str)] = &[
    ("scm", "Source control: diff against uncommitted, the branch, or a commit."),
    ("pr", "Pull requests: review files, checks, comments, and an AI review guide."),
    ("issues", "This project's issues (GitHub, GitLab, Linear, Jira)."),
    ("automations", "Webhooks that start tasks or workflows, with their deliveries."),
    ("workflows", "Durable workflow runs and the Needs You inbox."),
    ("cleanup", "Worktrees that are done with, and deleting them."),
    ("handoff", "Continue on another computer: this chat and its unpushed work, in one file."),
    ("link", "Link another computer (its address and Connect Phone code) so agents here can hand it tasks."),
    ("welcome", "Set up the engines: what each needs, and conversations from elsewhere that continue here."),
    ("diagnostics", "Korupsi's processes with their CPU and memory, and the latest failures."),
    ("acp", "The ACP Registry: install coding agents with one click, and open the sessions an ACP agent keeps."),
    ("devices", "iOS Simulators and Android devices: boot one, open a URL on it, or attach a screenshot of it."),
    ("ssh", "Set up a server over SSH: makelar-daemon runs there and its chats are reachable from here (`/ssh user@host`, `/ssh stop user@host`)."),
    ("add-folder", "Add another folder (repository) to this project: the agent can read and edit it too, from the next session on."),
    ("watch", "Watch this chat's pull request: fix failing CI and review comments, auto-merge, archive when merged. `/watch off` stops."),
    ("triage", "Triage an issue: a new chat finds out what's wrong with Korupsi here and drafts an issue."),
    ("fanout", "One prompt to several engines or models, each in a tab and worktree of its own."),
    ("fork", "A new tab with this chat up to the last finished reply."),
    ("merge", "In a fork: send what was done here back to the chat it came from, with that chat's next message."),
    ("tools", "MCP servers and skills on or off in this chat only (`/tools off github`, `/tools off skill:pdf`, `/tools on …`, `/tools reset`)."),
    ("trust-layout", "Approve this project's worktree-layout create/remove scripts as they are now (`/trust-layout off` withdraws it)."),
];

#[cfg(test)]
mod tests {
    #[test]
    fn hub_commands_are_unique() {
        let mut names: Vec<&str> = super::COMMANDS.iter().map(|(n, _)| *n).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), super::COMMANDS.len());
    }
}
