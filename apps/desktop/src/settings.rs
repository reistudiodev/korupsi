//! Settings, as the macOS app's Vibe Settings page (`VibeSettings.swift`,
//! `VibeSettingsPanes.swift`): the categories on the left (with search), the
//! chosen one's form on the right.
//!
//! General, Appearance and Korupsi Plugins are the app's own. The others
//! draw what the Makelar Code plugin publishes while the page is open
//! (`_settings`, `_customize`; its `host_settings.rs`) and send back the
//! actions its own Settings and Customize screens use.
//!
//! Every pane is a flat list of [`Row`]s; a control on a row names a
//! [`Cmd`] by index, which the UI hands back with the chosen value.

use std::collections::HashMap;

use serde_json::Value;

// ── Categories ───────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cat {
    General,
    Appearance,
    AppPlugins,
    /// The chosen engine (`Page::engine`): installed, signed in, how it starts.
    Engine,
    Model,
    Permissions,
    Mcp,
    Account,
    Plugins,
    Skills,
    Hooks,
    Memory,
    Agents,
    Styles,
    /// This isolated window's own (only shown in one): the engines in its
    /// container, their isolation accounts, and those accounts' usage.
    IsoEngines,
    IsoAccounts,
    IsoUsage,
}

impl Cat {
    pub const ALL: [Cat; 17] = [
        Cat::General,
        Cat::Appearance,
        Cat::AppPlugins,
        Cat::Engine,
        Cat::Model,
        Cat::Permissions,
        Cat::Mcp,
        Cat::Account,
        Cat::Plugins,
        Cat::Skills,
        Cat::Hooks,
        Cat::Memory,
        Cat::Agents,
        Cat::Styles,
        Cat::IsoEngines,
        Cat::IsoAccounts,
        Cat::IsoUsage,
    ];

    /// Its index in `ALL` (the UI picks its icon by it).
    pub fn id(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    pub fn from_id(id: usize) -> Cat {
        Self::ALL.get(id).copied().unwrap_or(Cat::General)
    }

    /// The list's section; the first has no title. The Engine section
    /// starts with the engine picker: its pages show that engine's settings.
    pub fn group(self) -> &'static str {
        match self {
            Cat::General | Cat::Appearance | Cat::AppPlugins => "",
            Cat::Engine | Cat::Model | Cat::Permissions | Cat::Mcp | Cat::Account => "Engine",
            Cat::Plugins | Cat::Skills | Cat::Hooks | Cat::Memory | Cat::Agents | Cat::Styles => "Customize",
            Cat::IsoEngines | Cat::IsoAccounts | Cat::IsoUsage => "This Isolated Window",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Cat::General => "General",
            Cat::Appearance => "Appearance",
            Cat::AppPlugins => "Korupsi Plugins",
            Cat::Engine => "Engine",
            Cat::Model => "Model & Reasoning",
            Cat::Permissions => "Permissions",
            Cat::Mcp => "MCP Servers",
            Cat::Account => "Account & Plan",
            Cat::Plugins => "Plugins",
            Cat::Skills => "Skills",
            Cat::Hooks => "Hooks",
            Cat::Memory => "Memory",
            Cat::Agents => "Agents",
            Cat::Styles => "Output Style",
            Cat::IsoEngines => "Engines",
            Cat::IsoAccounts => "Accounts",
            Cat::IsoUsage => "Plan & Usage",
        }
    }

    /// The line under the title, about `engine` (its name) for its pages.
    pub fn subtitle(self, engine: &str) -> String {
        match self {
            Cat::General => "The workspace, and what every engine shares.".into(),
            Cat::Appearance => "The colors of the whole window: editor, sidebar, chat and terminal.".into(),
            Cat::AppPlugins => "Panels, themes and languages added to Korupsi.".into(),
            Cat::Engine => format!("{engine}: installed, signed in, and how it starts."),
            Cat::Model => format!("{engine} · applies from the next message; the chat goes on."),
            Cat::Permissions => format!("What {engine} may do without asking."),
            Cat::Mcp => format!("Tools and data sources {engine} connects to."),
            Cat::Account => format!("{engine}'s account, plan and limits."),
            Cat::Plugins => "Claude Code plugins and the marketplaces they come from.".into(),
            Cat::Skills => format!("How {engine} sees each skill."),
            Cat::Hooks => format!("Commands that run when {engine} does something."),
            Cat::Memory => format!("Instructions and notes {engine} reads at the start of a chat."),
            Cat::Agents => format!("Subagents {engine} can hand work to."),
            Cat::Styles => format!("How {engine} writes its answers."),
            Cat::IsoEngines => "The engines inside this window's container. Other windows use this Mac's.".into(),
            Cat::IsoAccounts => "Sign-ins for the container only, apart from this Mac's.".into(),
            Cat::IsoUsage => "What the isolation accounts have used.".into(),
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Cat::General => "engine default new chats conversations fresh start compact context settings.json files check mode lock in vibe agent korupsi bot frame monitor fps performance",
            Cat::Appearance => "text size font zoom larger smaller theme color colour dark light mode system accent palette",
            Cat::AppPlugins => "plugins extensions panels themes languages install folder",
            Cat::Engine => "engine claude code codex gemini copilot antigravity makelar api model pi custom cli acp opencode binary path flags environment variables codex_home connection install update version show in menu",
            Cat::Model => "model effort reasoning thinking fast mode temperature tokens context window code review graph",
            Cat::Permissions => "permissions mode rules allow deny ask bypass sandbox plan approval yolo autopilot tools",
            Cat::Mcp => "mcp servers tools stdio http sse sign in oauth",
            Cat::Account => "account plan usage limits sign in sign out login logout remote control chrome design update",
            Cat::Plugins => "plugins marketplace install uninstall update",
            Cat::Skills => "skills slash commands name only user only off preview",
            Cat::Hooks => "hooks command pretooluse posttooluse stop session matcher",
            Cat::Memory => "memory claude.md agents.md gemini.md instructions auto memory saved memories",
            Cat::Agents => "agents subagents new agent explore plan",
            Cat::Styles => "output style styles explanatory learning terse",
            Cat::IsoEngines => "isolation isolated container engines install add claude codex antigravity gemini",
            Cat::IsoAccounts => "isolation isolated container accounts sign in sign out login token api key keychain",
            Cat::IsoUsage => "isolation isolated container plan usage limits",
        }
    }

    /// Every word of `query` appears in its name, section or keywords.
    pub fn matches(self, query: &str) -> bool {
        let hay = format!("{} {} {}", self.title(), self.group(), self.keywords()).to_lowercase();
        query.to_lowercase().split_whitespace().all(|w| hay.contains(w))
    }

    /// Claude Code's page drawn from `_customize` (asked for with `customize_load`).
    pub fn is_customize(self) -> bool {
        matches!(self, Cat::Plugins | Cat::Skills | Cat::Hooks | Cat::Memory | Cat::Agents | Cat::Styles)
    }

    /// Drawn from what the plugin publishes.
    pub fn needs_plugin(self) -> bool {
        !matches!(self, Cat::General | Cat::Appearance | Cat::AppPlugins) && !self.is_isolation()
    }

    /// One of the isolated window's own pages.
    pub fn is_isolation(self) -> bool {
        matches!(self, Cat::IsoEngines | Cat::IsoAccounts | Cat::IsoUsage)
    }

    /// The name the plugin's engine pages use (`engineConfigs[].pages`).
    pub fn page_key(self) -> &'static str {
        match self {
            Cat::Engine => "engine",
            Cat::Model => "model",
            Cat::Permissions => "permissions",
            Cat::Mcp => "mcp",
            Cat::Account => "account",
            Cat::Plugins => "plugins",
            Cat::Skills => "skills",
            Cat::Hooks => "hooks",
            Cat::Memory => "memory",
            Cat::Agents => "agents",
            Cat::Styles => "styles",
            _ => "",
        }
    }
}

/// The engine whose settings the Engine pages show: the one picked in the
/// sidebar, else the chat's.
pub fn shown_engine(page_engine: &str, settings: Option<&Value>) -> String {
    if !page_engine.is_empty() {
        return page_engine.to_owned();
    }
    settings.and_then(|s| s["engine"].as_str()).unwrap_or("claude").to_owned()
}

/// The sidebar's engine picker: (id, label) of every engine with settings.
pub fn engine_choices(settings: Option<&Value>) -> Vec<(String, String)> {
    let list = settings.and_then(|s| s["engineConfigs"].as_array()).cloned().unwrap_or_default();
    let mut out: Vec<(String, String)> = list
        .iter()
        .filter_map(|e| {
            let id = e["id"].as_str()?.to_owned();
            let label = text(&e["label"]);
            let label = match (flag(&e["ready"]), id.starts_with("acp:")) {
                (true, _) => label,
                (false, true) => format!("{label} — Not Installed"),
                (false, false) => format!("{label} — Needs Setup"),
            };
            Some((id, label))
        })
        .collect();
    if out.is_empty() {
        out.push(("claude".into(), "Claude Code".into()));
    }
    out
}

/// An engine's name, from its id.
pub fn engine_label(settings: Option<&Value>, id: &str) -> String {
    settings
        .and_then(|s| s["engineConfigs"].as_array())
        .and_then(|l| l.iter().find(|e| e["id"] == id))
        .map(|e| text(&e["label"]))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| if id == "claude" { "Claude Code".into() } else { id.to_owned() })
}

/// Something in the category needs the user: a server that failed or waits
/// for sign-in, or the account is signed out.
pub fn needs_attention(cat: Cat, settings: Option<&Value>, engine: &str) -> bool {
    let Some(s) = settings else { return false };
    let claude = engine == "claude";
    match cat {
        Cat::Engine => s["engineConfigs"].as_array().and_then(|l| l.iter().find(|e| e["id"] == engine)).is_some_and(|e| e["ready"] == false),
        Cat::Account if claude => s["account"].is_object() && s["account"]["signedIn"] == false,
        Cat::Mcp if claude => s["mcp"]["servers"]
            .as_array()
            .is_some_and(|list| list.iter().any(|v| matches!(v["status"].as_str(), Some("failed" | "needs-auth")))),
        _ => false,
    }
}

// ── Rows ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    /// A section's title (with link buttons on the right).
    Header,
    /// The grey text under a section.
    Footer,
    /// A form row: title, detail, value, and a control or buttons.
    #[default]
    Item,
    /// A bold label inside a section (a group of rules).
    Subhead,
    /// The theme gallery (the UI draws the theme cards there).
    Themes,
    /// A sample of chat text at the picked text size.
    TextPreview,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Control {
    #[default]
    None,
    Toggle,
    Picker,
    Field,
    Secure,
    /// A spinner before the title ("Reading…").
    Busy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Status {
    #[default]
    None,
    Ok,
    Warn,
    Error,
    /// A dimmed icon (a quiet state: off, configured).
    Quiet,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Button {
    pub label: String,
    pub cmd: usize,
    pub primary: bool,
    pub destructive: bool,
    pub enabled: bool,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Row {
    pub kind: Kind,
    pub title: String,
    pub detail: String,
    /// A third line, in the danger color (a server's error).
    pub error: String,
    /// Shown on the right (read-only), or a field's text.
    pub value: String,
    pub status: Status,
    pub mono: bool,
    pub control: Control,
    pub on: bool,
    pub enabled: bool,
    pub options: Vec<String>,
    pub selected: i32,
    /// A field's draft key, and its prompt.
    pub key: String,
    pub placeholder: String,
    /// What the control does (toggle, pick, field Enter).
    pub cmd: usize,
    pub buttons: Vec<Button>,
    /// The "…" menu.
    pub menu: Vec<Button>,
    /// Its section's first and last row (the card's rounded corners).
    pub first: bool,
    pub last: bool,
    /// The search finds it: lit, and the first one is
    /// scrolled to.
    pub highlight: bool,
    pub first_match: bool,
}

/// Whether every word of `query` is in a row's title or detail (a form
/// row or a bold label; not section titles or notes).
pub fn row_matches(row: &Row, query: &str) -> bool {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
    if words.is_empty() || !matches!(row.kind, Kind::Item | Kind::Subhead) {
        return false;
    }
    let hay = format!("{} {}", row.title, row.detail).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Where a value sent with an action comes from.
#[derive(Clone, PartialEq, Debug)]
pub enum Src {
    Draft(String),
    Text(String),
    /// The value the control was set to (a picked option's value; a
    /// toggle's `true`/`false`).
    Chosen,
    ChosenBool,
}

/// What the app itself does (not the plugin).
#[derive(Clone, PartialEq, Debug)]
pub enum Local {
    /// A picker that only fills a draft (Kind, Save in).
    Draft(String),
    Copy(String),
    Reveal(String),
    Theme,
    ThemeMode,
    ThemeFilter,
    TextSize,
    Mode,
    FrameMonitor,
    OpenAtLastUser,
    QuitConfirm,
    FormatOnSave,
    EditorFontSize,
    EditorTabSize,
    EditorInsertSpaces,
    EditorWordWrap,
    EditorTrimWhitespace,
    EditorFinalNewline,
    EditorDefaultFormatter,
    StartPlugin,
    Decide(bool),
    OpenPluginsFolder,
    /// Show this engine's page (`Cat` id): a link to where a setting lives.
    Goto(String, usize),
    /// Close the page and open one of the window's sheets (`usage`).
    Sheet(String),
    /// An isolated window's engines and accounts: (what, engine id).
    Iso(String, String),
    /// Make Korupsi the default browser (true), or give it back.
    DefaultBrowser(bool),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Cmd {
    /// A plugin action: `{v}` in it is the chosen value. `leave` closes
    /// the page first (it shows something in the chat or editor).
    Plugin { action: String, values: Vec<(String, Src)>, leave: bool, clear: Vec<String>, confirm: Option<Confirm> },
    Local(Local),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub button: String,
    pub destructive: bool,
}

/// A plugin action sending `key` = the chosen value (the action's name).
fn chosen_cmd(key: &str) -> Cmd {
    Cmd::Plugin { action: key.into(), values: vec![(key.into(), Src::Chosen)], leave: false, clear: Vec::new(), confirm: None }
}

/// A toggle's plugin action, with its new state as `key`.
fn chosen_bool(key: &str) -> Cmd {
    Cmd::Plugin { action: key.into(), values: vec![(key.into(), Src::ChosenBool)], leave: false, clear: Vec::new(), confirm: None }
}

/// A plugin action with no values (`{v}` in it: the chosen value).
fn plain(action: impl Into<String>) -> Cmd {
    Cmd::Plugin { action: action.into(), values: Vec::new(), leave: false, clear: Vec::new(), confirm: None }
}

/// A picker's options: `[[value, label], …]` from the plugin.
fn options(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| Some((o[0].as_str()?.to_owned(), o[1].as_str().unwrap_or(o[0].as_str()?).to_owned())))
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().map(str::to_owned).unwrap_or_default()
}

fn flag(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

// ── The app's side ───────────────────────────────────────────────────────

/// What General, Appearance and Korupsi Plugins show.
#[derive(Clone, Debug, Default)]
pub struct AppInfo {
    /// `"lock-in"`, `"vibe"`, or `"agent"`.
    pub mode: String,
    pub perf_shown: bool,
    pub open_at_last_user: bool,
    /// ⌘Q: "hold", "double" or "direct".
    pub quit_confirm: String,
    /// Saving runs Format Document first.
    pub format_on_save: bool,
    pub editor_font_size: String,
    pub editor_tab_size: String,
    pub editor_insert_spaces: bool,
    pub editor_word_wrap: bool,
    pub editor_trim_whitespace: bool,
    pub editor_final_newline: bool,
    pub editor_default_formatter: String,
    /// The chat's text size: one of `TEXT_SIZES`' values.
    pub text_size: String,
    /// "light", "dark", "system" or "" (another theme).
    pub theme_mode: String,
    /// (name, kind, detail) of every installed Korupsi plugin.
    pub plugins: Vec<(String, String, String)>,
    pub plugins_dir: String,
    /// The Makelar Code plugin is installed / its panel is the one running
    /// / it waits for the user's permission / why it stopped.
    pub agent_installed: bool,
    pub agent_running: bool,
    pub agent_asking: bool,
    pub agent_problem: String,
    /// This window is isolated: its container's engines and accounts.
    pub isolation: Option<IsoInfo>,
    /// Korupsi as the default browser (macOS, installed app only).
    pub browser: Option<crate::default_browser::Status>,
}

/// An account's usage lines as (label, value).
pub type UsageLines = Vec<(String, String)>;

/// What an isolated window's own pages show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IsoInfo {
    pub engines: Vec<IsoEngineInfo>,
    /// Still looking (the container, the Keychain).
    pub reading: bool,
    pub signing_in: Option<IsoSignIn>,
    /// The last thing that went wrong, by engine id.
    pub problem: Option<(String, String)>,
    /// (engine id, label, lines) of each account's usage.
    pub usage: Vec<(String, String, UsageLines)>,
    pub usage_reading: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IsoEngineInfo {
    pub id: String,
    pub label: String,
    /// Its version in this container; `None`: not in it.
    pub version: Option<String>,
    pub adding: bool,
    /// "none", "subscription" or "api-key".
    pub account: String,
    /// The key, masked.
    pub masked: String,
    /// It can sign in with a subscription (else only a key).
    pub subscription: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IsoSignIn {
    pub engine: String,
    pub url: String,
    /// It waits for a code from the browser.
    pub wants_code: bool,
    /// The last lines of its screen (a device code, an error).
    pub screen: String,
}

/// The chat's text sizes: (value, label, scale).
pub const TEXT_SIZES: [(&str, &str, f32); 4] = [("small", "Small", 0.9), ("default", "Default", 1.0), ("large", "Large", 1.15), ("larger", "Larger", 1.3)];

pub const THEME_FILTERS: [&str; 3] = ["All", "Dark", "Light"];

// ── The page ─────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
pub struct Page {
    pub open: bool,
    pub cat: Option<Cat>,
    pub query: String,
    /// What's typed in fields and picked in local pickers, by key.
    pub drafts: HashMap<String, String>,
    pub cmds: Vec<Cmd>,
    pub theme_filter: usize,
    /// The plugin instance `settings_open` was sent to, and whether
    /// `customize_load` was.
    pub opened_for: Option<String>,
    pub customize_asked: bool,
    /// A command waiting for the confirmation dialog.
    pub pending: Option<(usize, String)>,
    /// The engine the Engine pages show (its id); empty: the chat's.
    pub engine: String,
    /// The sidebar picker's engines, in its order.
    pub engine_ids: Vec<String>,
}

impl Page {
    pub fn cat(&self) -> Cat {
        self.cat.unwrap_or(Cat::General)
    }

    pub fn draft(&self, key: &str) -> String {
        self.drafts.get(key).cloned().unwrap_or_default()
    }

    fn draft_or(&self, key: &str, default: &str) -> String {
        self.drafts.get(key).cloned().unwrap_or_else(|| default.to_owned())
    }

    /// The categories the search lets through.
    #[cfg(test)]
    pub fn categories(&self) -> Vec<Cat> {
        Cat::ALL.into_iter().filter(|c| c.matches(&self.query)).collect()
    }

    /// The categories the search lets through by their name or keywords,
    /// or by a row of theirs ("word wrap" finds General's row).
    pub fn categories_with(&self, app: &AppInfo, settings: Option<&Value>, customize: Option<&Value>) -> Vec<Cat> {
        let query = self.query.trim();
        Cat::ALL
            .into_iter()
            .filter(|c| !c.is_isolation() || app.isolation.is_some())
            .filter(|c| {
                c.matches(query)
                    || (!query.is_empty() && {
                        let mut page = Page { cat: Some(*c), ..self.clone() };
                        page.build(app, settings, customize).iter().any(|r| row_matches(r, query))
                    })
            })
            .collect()
    }

    /// The values and action a plugin command sends, `chosen` filled in.
    pub fn resolve(&self, cmd: &Cmd, chosen: &str) -> Option<(String, Vec<(String, Value)>)> {
        let Cmd::Plugin { action, values, .. } = cmd else { return None };
        let values = values
            .iter()
            .map(|(k, src)| {
                let v = match src {
                    Src::Draft(d) => Value::String(self.draft(d)),
                    Src::Text(t) => Value::String(t.clone()),
                    Src::Chosen => Value::String(chosen.to_owned()),
                    Src::ChosenBool => Value::Bool(chosen == "true"),
                };
                (k.clone(), v)
            })
            .collect();
        Some((action.replace("{v}", chosen), values))
    }

    /// Builds the chosen category's rows (and its commands).
    pub fn build(&mut self, app: &AppInfo, settings: Option<&Value>, customize: Option<&Value>) -> Vec<Row> {
        let mut f = Form { page: self, rows: Vec::new(), cmds: Vec::new() };
        let cat = f.page.cat();
        if cat.needs_plugin() && !f.agent_ready(app, settings) {
            // Shown above; nothing else to draw.
        } else {
            let s = settings.cloned().unwrap_or(Value::Null);
            let engine = shown_engine(&f.page.engine, settings);
            match cat {
                Cat::General => f.general(app, &s),
                Cat::Appearance => f.appearance(app),
                Cat::AppPlugins => f.app_plugins(app),
                Cat::IsoEngines | Cat::IsoAccounts | Cat::IsoUsage => f.isolation(cat, app),
                Cat::Engine => {
                    f.outcome_section(&s["message"]);
                    if let Some(iso) = &app.isolation {
                        f.iso_engine_section(&engine, &iso.clone());
                    }
                    f.engine_page(&engine, &s);
                }
                Cat::Account if app.isolation.is_some() => {
                    let iso = app.isolation.clone().unwrap_or_default();
                    if !f.iso_engine_account(&engine, &iso) {
                        f.outcome_section(&s["message"]);
                        if engine == "claude" {
                            f.settings_pane(cat, &s);
                        } else {
                            f.engine_published(cat, &engine, &s);
                        }
                    }
                }
                _ if engine == "claude" && cat.is_customize() => f.customize(cat, &s, customize),
                _ if engine == "claude" => {
                    f.outcome_section(&s["message"]);
                    f.settings_pane(cat, &s);
                }
                _ => {
                    f.outcome_section(&s["message"]);
                    f.engine_published(cat, &engine, &s);
                }
            }
        }
        let Form { rows, cmds, .. } = f;
        self.cmds = cmds;
        let mut rows = mark_sections(rows);
        let mut first = true;
        for r in rows.iter_mut() {
            if row_matches(r, &self.query) {
                r.highlight = true;
                r.first_match = std::mem::take(&mut first);
            }
        }
        rows
    }
}

/// Every setting row the command palette can jump to:
/// (category, row title), from the app's own categories and, when the
/// plugin published them, its settings.
pub fn palette_rows(app: &AppInfo, settings: Option<&Value>) -> Vec<(Cat, String)> {
    let mut out = Vec::new();
    for cat in Cat::ALL.into_iter().filter(|c| !c.is_customize() && (!c.needs_plugin() || settings.is_some())) {
        let mut page = Page { cat: Some(cat), ..Page::default() };
        for r in page.build(app, settings, None) {
            let title = r.title.trim();
            if r.kind == Kind::Item && !title.is_empty() && !out.iter().any(|(c, t): &(Cat, String)| *c == cat && t == title) {
                out.push((cat, title.to_owned()));
            }
        }
    }
    clear_choices();
    out
}

/// Sets `first`/`last` on the rows of each section's card.
fn mark_sections(mut rows: Vec<Row>) -> Vec<Row> {
    let card = |r: &Row| matches!(r.kind, Kind::Item | Kind::Subhead | Kind::Themes);
    for i in 0..rows.len() {
        if !card(&rows[i]) {
            continue;
        }
        rows[i].first = i == 0 || !card(&rows[i - 1]);
        rows[i].last = i + 1 == rows.len() || !card(&rows[i + 1]);
    }
    rows
}

struct Form<'a> {
    page: &'a mut Page,
    rows: Vec<Row>,
    cmds: Vec<Cmd>,
}

impl Form<'_> {
    fn cmd(&mut self, cmd: Cmd) -> usize {
        self.cmds.push(cmd);
        self.cmds.len() - 1
    }

    /// A plugin action with no values.
    fn act(&mut self, action: impl Into<String>) -> usize {
        self.cmd(Cmd::Plugin { action: action.into(), values: Vec::new(), leave: false, clear: Vec::new(), confirm: None })
    }

    fn leave(&mut self, action: impl Into<String>) -> usize {
        self.cmd(Cmd::Plugin { action: action.into(), values: Vec::new(), leave: true, clear: Vec::new(), confirm: None })
    }


    fn confirmed(&mut self, action: impl Into<String>, title: String, message: &str, button: &str, destructive: bool) -> usize {
        let confirm = Some(Confirm { title, message: message.into(), button: button.into(), destructive });
        self.cmd(Cmd::Plugin { action: action.into(), values: Vec::new(), leave: false, clear: Vec::new(), confirm })
    }

    /// A plugin action sending drafts (`(key sent, draft key)`), clearing
    /// `clear` after.
    fn submit(&mut self, action: &str, values: &[(&str, &str)], clear: &[&str], leave: bool) -> usize {
        let values = values.iter().map(|(k, d)| (k.to_string(), Src::Draft(d.to_string()))).collect();
        self.cmd(Cmd::Plugin { action: action.into(), values, leave, clear: clear.iter().map(|c| c.to_string()).collect(), confirm: None })
    }

    fn local(&mut self, l: Local) -> usize {
        self.cmd(Cmd::Local(l))
    }

    fn button(&mut self, label: &str, cmd: usize) -> Button {
        Button { label: label.into(), cmd, primary: false, destructive: false, enabled: true }
    }

    fn primary(&mut self, label: &str, cmd: usize) -> Button {
        Button { primary: true, ..self.button(label, cmd) }
    }

    fn header(&mut self, title: &str) {
        self.rows.push(Row { kind: Kind::Header, title: title.into(), ..Default::default() });
    }

    fn header_with(&mut self, title: &str, buttons: Vec<Button>) {
        self.rows.push(Row { kind: Kind::Header, title: title.into(), buttons, ..Default::default() });
    }

    fn footer(&mut self, text: &str) {
        if !text.is_empty() {
            self.rows.push(Row { kind: Kind::Footer, title: text.into(), ..Default::default() });
        }
    }

    fn item(&mut self, row: Row) {
        self.rows.push(Row { kind: Kind::Item, enabled: true, ..row });
    }

    fn note(&mut self, text: &str) {
        self.item(Row { detail: text.into(), ..Default::default() });
    }

    fn reading(&mut self, what: &str) {
        self.item(Row { title: format!("Reading {what}…"), control: Control::Busy, ..Default::default() });
    }

    fn info(&mut self, title: &str, value: &str) {
        self.item(Row { title: title.into(), value: value.into(), ..Default::default() });
    }

    fn with_buttons(&mut self, title: &str, detail: &str, buttons: Vec<Button>) {
        self.item(Row { title: title.into(), detail: detail.into(), buttons, ..Default::default() });
    }

    fn toggle(&mut self, title: &str, detail: &str, on: bool, enabled: bool, cmd: usize) {
        self.item(Row { title: title.into(), detail: detail.into(), control: Control::Toggle, on, enabled, cmd, ..Default::default() });
    }

    /// A picker over `(value, label)`s. A value the list doesn't have (set
    /// in a file) still shows. The cmd gets the option's value.
    fn picker(&mut self, title: &str, detail: &str, opts: &[(String, String)], selected: &str, cmd: Cmd) {
        let mut opts = opts.to_vec();
        if !selected.is_empty() && !opts.iter().any(|(v, _)| v == selected) {
            opts.push((selected.to_owned(), selected.to_owned()));
        }
        let index = opts.iter().position(|(v, _)| v == selected).map_or(-1, |i| i as i32);
        // The UI sends the index; `chosen` maps it back.
        let choice = self.cmd(cmd);
        let values: Vec<String> = opts.iter().map(|(v, _)| v.clone()).collect();
        CHOICES.with(|c| c.borrow_mut().insert(choice, values));
        self.item(Row {
            title: title.into(),
            detail: detail.into(),
            control: Control::Picker,
            options: opts.into_iter().map(|(_, l)| l).collect(),
            selected: index,
            cmd: choice,
            ..Default::default()
        });
    }

    /// A picker kept in a draft (`key`), for a form's submit.
    fn draft_picker(&mut self, title: &str, key: &str, opts: &[(String, String)], default: &str) {
        let chosen = self.page.draft_or(key, default);
        self.picker(title, "", opts, &chosen, Cmd::Local(Local::Draft(key.into())));
    }

    fn field(&mut self, title: &str, key: &str, placeholder: &str, enter: Option<usize>) {
        let value = self.page.draft(key);
        self.item(Row {
            title: title.into(),
            control: Control::Field,
            value,
            key: key.into(),
            placeholder: placeholder.into(),
            cmd: enter.unwrap_or(usize::MAX),
            ..Default::default()
        });
    }

    fn filled(&self, key: &str) -> bool {
        !self.page.draft(key).trim().is_empty()
    }

    fn outcome(&mut self, message: &Value) {
        if message.is_object() {
            let error = flag(&message["error"]);
            self.item(Row { title: text(&message["text"]), status: if error { Status::Error } else { Status::Ok }, ..Default::default() });
        }
    }

    fn outcome_section(&mut self, message: &Value) {
        if message.is_object() {
            self.outcome(message);
        }
    }

    /// The agent isn't there to ask: says why, with what fixes it. True
    /// when it is.
    fn agent_ready(&mut self, app: &AppInfo, settings: Option<&Value>) -> bool {
        if !app.agent_installed {
            self.header("Makelar Code");
            self.item(Row {
                title: "Makelar Code isn't installed".into(),
                detail: "These settings come from the Makelar Code plugin (makelar-code). Install it from the Plugins view.".into(),
                status: Status::Warn,
                ..Default::default()
            });
            return false;
        }
        if app.agent_asking {
            self.header("Makelar Code");
            let (allow, deny) = (self.local(Local::Decide(true)), self.local(Local::Decide(false)));
            let buttons = vec![self.button("Don't Allow", deny), self.primary("Allow", allow)];
            self.item(Row {
                title: "Makelar Code asks for access".into(),
                detail: "It needs your permission to run before it can show its settings.".into(),
                status: Status::Warn,
                buttons,
                ..Default::default()
            });
            return false;
        }
        if !app.agent_running {
            self.header("Makelar Code");
            let start = self.local(Local::StartPlugin);
            let buttons = vec![self.primary("Start", start)];
            let detail = if app.agent_problem.is_empty() { "Its settings show once the chat is running.".to_owned() } else { app.agent_problem.clone() };
            self.item(Row {
                title: "Makelar Code isn't running".into(),
                detail,
                status: if app.agent_problem.is_empty() { Status::Quiet } else { Status::Error },
                buttons,
                ..Default::default()
            });
            return false;
        }
        if settings.is_none() {
            self.header("");
            self.reading("Makelar Code's settings");
            return false;
        }
        true
    }

    // ── General ──────────────────────────────────────────────────────────

    fn general(&mut self, app: &AppInfo, s: &Value) {
        self.header("Workspace");
        let modes = vec![
            ("lock-in".to_owned(), "Lock In".to_owned()),
            ("vibe".to_owned(), "Vibe".to_owned()),
            ("agent".to_owned(), "Agent".to_owned()),
        ];
        let current = match app.mode.as_str() {
            "vibe" => "vibe",
            "agent" => "agent",
            _ => "lock-in",
        };
        self.picker(
            "Mode",
            "Lock In: the editor, with chats beside it. Vibe: Makelar Code chat. Agent: Korupsi Bot multi-agent workspace.",
            &modes,
            current,
            Cmd::Local(Local::Mode),
        );
        let fps = self.local(Local::FrameMonitor);
        self.toggle("Frame monitor", "Frames per second, CPU and memory, in the corner of the window.", app.perf_shown, true, fps);
        let open_last = self.local(Local::OpenAtLastUser);
        self.toggle(
            "Open chats at last user message",
            "When switching to a conversation, scroll to your last message instead of the bottom.",
            app.open_at_last_user,
            true,
            open_last,
        );
        let quit_modes = vec![
            ("hold".to_owned(), if cfg!(target_os = "macos") { "Hold ⌘Q" } else { "Press Ctrl+Q twice" }.to_owned()),
            ("double".to_owned(), "Press twice".to_owned()),
            ("direct".to_owned(), "Quit at once".to_owned()),
        ];
        self.picker(
            "Quitting",
            "So a stray shortcut doesn't close every window. Quit picked from the menu always quits at once.",
            &quit_modes,
            &app.quit_confirm,
            Cmd::Local(Local::QuitConfirm),
        );

        if let Some(b) = &app.browser {
            self.header("Web Browser");
            let (title, detail, button) = if b.ours {
                (
                    "Korupsi is the default browser",
                    format!("Pages other apps open show in the chat window's browser panel; Open in Browser there hands one to {}.", b.other),
                    format!("Give Back to {}", b.other),
                )
            } else {
                (
                    "Default browser",
                    format!("{} opens links. As the default browser, Korupsi shows them in the chat window's browser panel, and hands them to {} when no chat window is open.", b.other, b.other),
                    "Make Korupsi the Default Browser".to_owned(),
                )
            };
            let cmd = self.local(Local::DefaultBrowser(!b.ours));
            let button = self.button(&button, cmd);
            self.with_buttons(title, &detail, vec![button]);
        }

        self.header("Editor");
        let font_sizes: Vec<(String, String)> = [10, 11, 12, 13, 14, 15, 16, 18, 20, 22]
            .into_iter()
            .map(|n| (n.to_string(), format!("{n} px")))
            .collect();
        self.picker("Font size", "Also adjustable with ⌘+ / ⌘- / ⌘0.", &font_sizes, &app.editor_font_size, Cmd::Local(Local::EditorFontSize));
        let tab_sizes: Vec<(String, String)> = [2, 4, 8].into_iter().map(|n| (n.to_string(), format!("{n} spaces"))).collect();
        self.picker("Tab size", "Default indentation width for files without detected indentation.", &tab_sizes, &app.editor_tab_size, Cmd::Local(Local::EditorTabSize));
        let spaces = self.local(Local::EditorInsertSpaces);
        self.toggle("Insert spaces", "Use spaces instead of tab characters when indenting.", app.editor_insert_spaces, true, spaces);
        let wrap = self.local(Local::EditorWordWrap);
        self.toggle("Word wrap", "Soft-wrap long lines at the editor width (⌥Z).", app.editor_word_wrap, true, wrap);
        let trim = self.local(Local::EditorTrimWhitespace);
        self.toggle("Trim trailing whitespace on save", "Strip trailing spaces and tabs from every line when saving.", app.editor_trim_whitespace, true, trim);
        let nl = self.local(Local::EditorFinalNewline);
        self.toggle("Insert final newline on save", "Ensure saved files end with a trailing line break.", app.editor_final_newline, true, nl);
        let fmt = self.local(Local::FormatOnSave);
        self.toggle("Format on save", "Saving runs the file's formatter first (rustfmt, Prettier, Ruff, gofmt, swift-format), as Format Document does.", app.format_on_save, true, fmt);
        let formatters: Vec<(String, String)> = [
            ("auto", "Auto (by language)"),
            ("rustfmt", "rustfmt"),
            ("prettier", "Prettier"),
            ("ruff", "Ruff"),
            ("black", "Black"),
            ("gofmt", "gofmt"),
            ("swift-format", "swift-format"),
            ("none", "Disabled"),
        ]
        .into_iter()
        .map(|(v, l)| (v.to_owned(), l.to_owned()))
        .collect();
        self.picker("Default formatter", "Preferred formatter when formatting documents.", &formatters, &app.editor_default_formatter, Cmd::Local(Local::EditorDefaultFormatter));

        if !app.agent_running || !s.is_object() {
            return;
        }
        let g = &s["general"];
        let check = self.act("engine_refresh");
        let again = self.button("Check Again", check);
        self.header_with("Engine", vec![again]);
        let pick = chosen_cmd("engine_default");
        self.picker("New chats use", "", &options(&g["engineOptions"]), &text(&g["default"]), pick);
        self.info("This chat", &text(&s["engineLabel"]));
        for e in g["engines"].as_array().cloned().unwrap_or_default() {
            self.engine_row(&e);
        }
        self.footer("A chat keeps its engine: to use another, pick it in the toolbar's engine menu.");
        if g["failoverOptions"].is_array() {
            let pick = chosen_cmd("failover_engine");
            self.picker("At a usage limit", "", &options(&g["failoverOptions"]), &text(&g["failover"]), pick);
            self.footer("When the engine hits a usage or rate limit, the chat can go on with another one: it gets the conversation so far and your last message.");
        }

        self.header("Conversations");
        let tip = chosen_cmd("context_tip_at");
        self.picker("Suggest a fresh start at", "", &options(&g["contextTips"]), &text(&g["contextTipAt"]), tip);
        self.footer("Every message resends the whole chat, so a long one costs more each time. Past this point a note above the input offers to compact it or start a new chat.");
        if g["suggestNextPrompt"].is_boolean() {
            let suggest = self.cmd(chosen_bool("toggle_suggest_next"));
            self.toggle(
                "Suggest the next message",
                "After each turn the text generator (below) guesses what you'll ask next; it shows greyed in the empty input and Tab takes it. Each guess is one short call.",
                flag(&g["suggestNextPrompt"]),
                true,
                suggest,
            );
        }

        if g["idleCompaction"].is_boolean() {
            let compact = self.cmd(chosen_bool("toggle_idle_compaction"));
            self.toggle(
                "Compact idle chats before the cache expires",
                "A long Claude Code chat (over 200K tokens) left idle sends /compact two minutes before its prompt cache expires, so the summary is read from the cache instead of paid for in full when you come back.",
                flag(&g["idleCompaction"]),
                true,
                compact,
            );
        }

        // The thread details card's rows.
        if let Some(rows) = g["threadRows"].as_array().filter(|r| !r.is_empty()) {
            self.header("Thread Details");
            for r in rows {
                let c = self.cmd(Cmd::Plugin { action: format!("thread_row:{}", text(&r["id"])), values: vec![("thread_row".into(), Src::ChosenBool)], leave: false, clear: Vec::new(), confirm: None });
                self.toggle(&text(&r["title"]), "", flag(&r["shown"]), true, c);
            }
            self.footer("What the This Thread card in the inspector's Context tab shows.");
        }

        // Where each setting in effect comes from: policy, this
        // computer's project file, the repository's, or yours.
        if let Some(origins) = g["origins"].as_array().filter(|o| !o.is_empty()) {
            self.header("Where Settings Come From");
            for o in origins {
                let key = text(&o[0]);
                self.info(key.strip_prefix("makelarCode.").unwrap_or(&key), &text(&o[1]));
            }
            let file = text(&g["projectFile"]);
            self.footer(&format!(
                "Project settings win over the repository's (.korupsi/settings.json), which win over yours; a managed policy's locked ones win over all.{}",
                if file.is_empty() { String::new() } else { format!(" This computer's settings for this project: {file}") }
            ));
        }

        if g["worktreeLocations"].is_array() {
            self.header("Worktrees");
            let location = chosen_cmd("worktree_location");
            self.picker("New worktrees go in", "", &options(&g["worktreeLocations"]), &text(&g["worktreeLocation"]), location);
            let prefix = chosen_cmd("worktree_prefix");
            self.picker("Branch prefix", "", &options(&g["worktreePrefixes"]), &text(&g["worktreePrefix"]), prefix);
            self.footer("Ignored files listed in the project's .worktreeinclude (gitignore patterns, e.g. .env*) are copied into each new worktree, so it runs as the project does. Other locations can be set in settings.json (makelarCode.worktree.location).");
        }

        let tg = &g["textGen"];
        if tg.is_object() {
            self.text_generation(tg);
        }
        if g["voice"].is_object() {
            self.voice(&g["voice"]);
        }

        if g["budgetOptions"].is_array() {
            self.header("Usage & Budget");
            let budget = chosen_cmd("budget_set");
            self.picker(
                "Session budget warning",
                "Show a notice once a session reaches this estimated cost.",
                &options(&g["budgetOptions"]),
                &text(&g["sessionBudgetUsd"]),
                budget,
            );
            for p in g["usageSummary"].as_array().cloned().unwrap_or_default() {
                let turns = p["turns"].as_u64().unwrap_or(0);
                let tokens = p["tokens"].as_u64().unwrap_or(0);
                let cost = p["costUsd"].as_f64().unwrap_or(0.0);
                let val = if turns == 0 {
                    "No activity".to_string()
                } else {
                    format!("{turns} turns · {} tok · ~${cost:.4}", format_compact_tokens(tokens))
                };
                self.info(&text(&p["label"]), &val);
            }
            self.footer("Tracked locally across all engines (Claude, Codex, Antigravity, API, ACP) in usage.jsonl. Local models count as $0.");
        }

        if g["notifications"].is_boolean() {
            self.header("Notifications");
            let notif_cmd = self.cmd(chosen_bool("toggle_notifications"));
            let notif_on = flag(&g["notifications"]);
            self.toggle(
                "Desktop notifications",
                "Alert when an agent finishes a long turn, finishes in a background tab, or asks for permission.",
                notif_on,
                true,
                notif_cmd,
            );
            let sound_cmd = self.cmd(chosen_bool("toggle_notification_sound"));
            self.toggle(
                "Notification sound",
                "Play a subtle system sound with desktop notifications.",
                flag(&g["notificationSound"]),
                notif_on,
                sound_cmd,
            );
        }

        if g["auditPath"].is_string() {
            let export_csv = self.act("audit_export_csv");
            let mut header_btns = vec![self.button("Export CSV", export_csv)];
            let audit_path = text(&g["auditPath"]);
            if !audit_path.is_empty() {
                let open_jsonl = self.leave(format!("open_any:{audit_path}"));
                header_btns.push(self.button("Open JSONL", open_jsonl));
            }
            self.header_with("Security & Audit", header_btns);
            let secrets = g["vaultSecrets"].as_u64().unwrap_or(0);
            self.info(
                "Secrets vault (XChaCha20-Poly1305)",
                &if secrets == 0 {
                    "No sealed MCP secrets yet".to_string()
                } else {
                    format!("{secrets} sealed secret(s) stored in vault.enc")
                },
            );
            let total = g["auditTotal"].as_u64().unwrap_or(0);
            self.info("Audit log entries", &format!("{total} recorded for this workspace"));
            for entry in g["auditRecent"].as_array().cloned().unwrap_or_default().into_iter().take(5) {
                let tool = text(&entry["tool"]);
                let decision = text(&entry["decision"]);
                let engine = text(&entry["engine"]);
                let target = text(&entry["target"]);
                let is_err = flag(&entry["isError"]);
                self.item(Row {
                    title: format!("{tool} ({decision})"),
                    detail: if target.is_empty() { engine } else { format!("{engine} · {target}") },
                    status: if is_err || decision == "denied" { Status::Warn } else { Status::Ok },
                    ..Default::default()
                });
            }
            self.footer("Tool executions and permission decisions are appended to audit JSONL with vault secrets automatically redacted.");
        }

        if g["memory"].is_object() {
            let open_user = self.leave("memory_open_user");
            let open_proj = self.leave("memory_open_project");
            // "Draft for me": the agent writes the project's
            // instructions file from the repository.
            let draft = self.leave("memory_draft");
            let mem_btns = vec![self.button("Edit User Memory", open_user), self.button("Edit Project Memory", open_proj), self.button("Draft for Me", draft)];
            self.header_with("Cross-Engine Memory", mem_btns);
            let ubytes = g["memory"]["userBytes"].as_u64().unwrap_or(0);
            let pbytes = g["memory"]["projectBytes"].as_u64().unwrap_or(0);
            self.info(
                "User memory (~/.korupsi/memory/user.md)",
                &if ubytes == 0 { "Empty".into() } else { format!("{ubytes} bytes") },
            );
            self.info(
                "Project memory (.korupsi/memory/project.md)",
                &if pbytes == 0 { "Empty".into() } else { format!("{pbytes} bytes") },
            );
            self.footer("Shared automatically across Claude, Antigravity, Makelar, Codex, API, and ACP engines (alongside AGENTS.md / CLAUDE.md / GEMINI.md).");
        }

        if g["schedules"].is_array() {
            self.header("Scheduled Tasks (Automations)");
            let list = g["schedules"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                self.note("No recurring tasks scheduled yet.");
            }
            for sc in list {
                let sid = text(&sc["id"]);
                let enabled = flag(&sc["enabled"]);
                let toggle = self.act(format!("schedule_toggle:{sid}"));
                let run_now = self.leave(format!("schedule_run:{sid}"));
                let del = self.act(format!("schedule_delete:{sid}"));
                let runs = sc["runs"].as_u64().unwrap_or(0);
                let last = text(&sc["lastStatus"]);
                let mut detail = format!("{} · {}", text(&sc["cron"]), text(&sc["engine"]));
                if !text(&sc["model"]).is_empty() {
                    detail.push_str(&format!(" ({})", text(&sc["model"])));
                }
                match text(&sc["destination"]).as_str() {
                    "thread" if text(&sc["delivery"]) == "steer" => detail.push_str(" · one chat, steers"),
                    "thread" => detail.push_str(" · one chat"),
                    "fresh" => detail.push_str(" · one chat, new session"),
                    _ => {}
                }
                if !text(&sc["gateScript"]).is_empty() {
                    detail.push_str(" · gated");
                }
                if last.is_empty() {
                    detail.push_str(&format!(" · {runs} run(s)"));
                } else {
                    detail.push_str(&format!(" · {last}"));
                }
                let sc_btns = vec![
                    self.button("Run Now", run_now),
                    self.button(if enabled { "Pause" } else { "Enable" }, toggle),
                    self.button("Delete", del),
                ];
                self.item(Row {
                    title: text(&sc["name"]),
                    detail,
                    status: if enabled { Status::Ok } else { Status::Quiet },
                    buttons: sc_btns,
                    ..Default::default()
                });
            }
            self.field("Task name", "sched_name", "Daily Dependency Audit", None);
            self.field("Cron (5-field, local time)", "sched_cron", "0 9 * * 1-5", None);
            self.field("Prompt", "sched_prompt", "Run cargo test and summarize failures", None);
            // The task's own engine and model: a model the
            // chosen engine doesn't list shows as its current one.
            let engines = g["scheduleEngines"].as_array().cloned().unwrap_or_default();
            if !engines.is_empty() {
                let engine_opts: Vec<(String, String)> = engines.iter().map(|e| (text(&e["id"]), text(&e["label"]))).collect();
                let default_engine = text(&g["scheduleEngine"]);
                self.draft_picker("Engine", "sched_engine", &engine_opts, &default_engine);
                let chosen = self.page.draft_or("sched_engine", &default_engine);
                if let Some(e) = engines.iter().find(|e| text(&e["id"]) == chosen) {
                    let models: Vec<(String, String)> = e["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|m| (text(&m[0]), text(&m[1])))
                        .collect();
                    if models.is_empty() {
                        self.note(&format!("Model: from {}'s own settings.", text(&e["label"])));
                    } else {
                        let current = text(&e["model"]);
                        let drafted = self.page.draft("sched_model");
                        let selected = if models.iter().any(|(id, _)| *id == drafted) { drafted } else { current };
                        self.picker("Model", "", &models, &selected, Cmd::Local(Local::Draft("sched_model".into())));
                    }
                }
            }
            // Where runs go and how they reach a working chat.
            let dests = [("new", "New chat each run"), ("thread", "One chat (continue conversation)"), ("fresh", "One chat (fresh session each run)")].map(|(v, l)| (v.to_owned(), l.to_owned()));
            self.draft_picker("Destination", "sched_destination", &dests, "new");
            if self.page.draft_or("sched_destination", "new") == "thread" {
                let deliveries = [("queue", "Queue: wait for the turn to end"), ("steer", "Steer or start: into the running turn")].map(|(v, l)| (v.to_owned(), l.to_owned()));
                self.draft_picker("Delivery", "sched_delivery", &deliveries, "queue");
            }
            self.field("Gate script (optional)", "sched_gate", "git fetch -q && test -n \"$(git log HEAD..@{u} --oneline)\"", None);
            let add = self.submit(
                "schedule_add",
                &[
                    ("sched_name", "sched_name"),
                    ("sched_cron", "sched_cron"),
                    ("sched_prompt", "sched_prompt"),
                    ("sched_destination", "sched_destination"),
                    ("sched_delivery", "sched_delivery"),
                    ("sched_gate", "sched_gate"),
                    ("sched_engine", "sched_engine"),
                    ("sched_model", "sched_model"),
                ],
                &["sched_name", "sched_prompt", "sched_gate"],
                false,
            );
            let add_btn = vec![Button { enabled: self.filled("sched_name") && self.filled("sched_prompt"), ..self.primary("Add Schedule", add) }];
            self.with_buttons("", "", add_btn);
            self.footer("Recurring tasks run in the background on their cron schedule and send a desktop notification when finished. A run that ends without a reply settles its chat quietly. A gate script runs first (60 s at most); any exit but 0 skips that run without using tokens.");
        }

        if g["missionHits"].is_array() {
            let exp_md = self.act("export_md");
            let exp_json = self.act("export_json");
            let exp_html = self.act("export_html");
            let exp_btns = vec![self.button("Export MD", exp_md), self.button("Export JSON", exp_json), self.button("Export HTML", exp_html)];
            self.header_with("Mission Control & Universal Export", exp_btns);
            self.field("Search all projects", "mission_q", "Search conversations across every workspace…", None);
            let search = self.submit("mission_search", &[("mission_q", "mission_q")], &[], false);
            let search_btn = vec![Button { enabled: self.filled("mission_q"), ..self.primary("Search", search) }];
            self.with_buttons("", "", search_btn);
            for h in g["missionHits"].as_array().cloned().unwrap_or_default().into_iter().take(6) {
                let open = self.leave(format!("open_any:{}", text(&h["path"])));
                let open_btns = vec![self.button("Open Transcript", open)];
                self.item(Row {
                    title: format!("{} ({})", text(&h["title"]), text(&h["engine"])),
                    detail: format!("{} · {}", text(&h["project"]), text(&h["snippet"])),
                    buttons: open_btns,
                    ..Default::default()
                });
            }
            self.footer("Full-text search scans Claude and Makelar transcripts across all workspaces. Export works for every engine.");
        }

        let check = self.act("check_settings");
        let check = self.button("Check for Mistakes", check);
        self.header_with("Settings Files", vec![check]);
        match g["files"].as_array() {
            None => {
                for (label, action) in [("Workspace", "open_settings_json"), ("User", "open_user_settings_json")] {
                    let open = self.leave(action);
                    let b = vec![self.button("Open", open)];
                    self.with_buttons(label, "", b);
                }
            }
            Some(files) if files.is_empty() => self.note("No settings files yet."),
            Some(files) => {
                for file in files.clone() {
                    let problems: Vec<String> = file["problems"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)).collect();
                    let path = text(&file["path"]);
                    let open = self.leave(format!("open_any:{path}"));
                    let buttons = vec![self.button("Open", open)];
                    self.item(Row {
                        title: text(&file["label"]),
                        detail: if problems.is_empty() { format!("{path} · fine") } else { format!("{path} · {}", problems.join("; ")) },
                        status: if problems.is_empty() { Status::Ok } else { Status::Warn },
                        buttons,
                        ..Default::default()
                    });
                }
            }
        }
        self.footer("Custom models, API keys and endpoints: makelarCode.claude.selectedModel and makelarCode.claude.environmentVariables. Claude Code's claudeCode.* keys work too.");
    }

    /// An engine: ready or what's missing, and the button that fixes it.
    fn engine_row(&mut self, e: &Value) {
        let ready = flag(&e["ready"]);
        let mut detail = text(&e["detail"]);
        if !flag(&e["asks"]) {
            detail = [detail, "Runs edits and commands without asking (its full-access setting).".into()].into_iter().filter(|d| !d.is_empty()).collect::<Vec<_>>().join("\n");
        }
        let mut buttons = Vec::new();
        if let (Some(title), Some(action)) = (e["fix"]["title"].as_str(), e["fix"]["action"].as_str()) {
            let c = self.act(action);
            buttons.push(self.button(title, c));
        }
        self.item(Row { title: text(&e["label"]), detail, status: if ready { Status::Ok } else { Status::Warn }, buttons, ..Default::default() });
    }

    // ── Appearance ───────────────────────────────────────────────────────

    fn appearance(&mut self, app: &AppInfo) {
        self.header("Mode");
        let modes = [("light", "Light"), ("dark", "Dark"), ("system", "System")].map(|(v, l)| (v.to_owned(), l.to_owned()));
        self.picker("Default theme", "", &modes, &app.theme_mode, Cmd::Local(Local::ThemeMode));
        self.footer("For the built-in Default theme. Picking a mode while another theme is on goes back to it; System follows the computer's light or dark setting.");

        let filters: Vec<(String, String)> = THEME_FILTERS.iter().map(|f| (f.to_string(), f.to_string())).collect();
        self.header("Theme");
        let filter = THEME_FILTERS[self.page.theme_filter.min(2)];
        self.picker("Show", "", &filters, filter, Cmd::Local(Local::ThemeFilter));
        let pick = self.local(Local::Theme);
        self.rows.push(Row { kind: Kind::Themes, cmd: pick, enabled: true, ..Default::default() });
        self.footer("A theme brings its own light or dark look. Its accent colors buttons, selection and highlights.");

        self.header("Text Size");
        let sizes: Vec<(String, String)> = TEXT_SIZES.iter().map(|(v, l, _)| (v.to_string(), l.to_string())).collect();
        self.picker("Chat text", "", &sizes, &app.text_size, Cmd::Local(Local::TextSize));
        self.rows.push(Row { kind: Kind::TextPreview, enabled: true, ..Default::default() });
        self.footer("Messages and the message box, in Vibe and in the chats beside the editor.");

        self.header("More Themes");
        let help = self.local(Local::OpenPluginsFolder);
        let buttons = vec![self.button("Open Plugins Folder", help)];
        self.with_buttons("Themes come from plugins", "Put a plugin with themes in the plugins folder, then pick it above.", buttons);
    }

    // ── Korupsi Plugins ──────────────────────────────────────────────────

    /// An isolated window's Engines, Accounts and Plan & Usage.
    fn isolation(&mut self, cat: Cat, app: &AppInfo) {
        let Some(iso) = &app.isolation else { return };
        let iso = iso.clone();
        let local = |f: &mut Self, what: &str, id: &str| f.local(Local::Iso(what.into(), id.into()));
        if iso.reading && iso.engines.is_empty() {
            self.header("");
            self.reading("this container");
            return;
        }
        match cat {
            Cat::IsoEngines => {
                self.header("In This Container");
                for e in &iso.engines {
                    let (detail, status) = match (&e.version, e.adding) {
                        (_, true) => ("Being put into the container…".to_owned(), Status::Quiet),
                        (Some(v), _) => (format!("Inside the container · {v}"), Status::Ok),
                        (None, _) => ("Not in this container".to_owned(), Status::None),
                    };
                    let buttons = if e.version.is_none() && !e.adding {
                        let add = local(self, "add", &e.id);
                        vec![self.button("Add to Container", add)]
                    } else {
                        Vec::new()
                    };
                    let control = if e.adding { Control::Busy } else { Control::None };
                    self.item(Row { title: e.label.clone(), detail, status, control, buttons, ..Default::default() });
                }
                self.footer("Engines run inside the container only: their shell, files and temp folder are the container's. Chats in this window can't use an engine that isn't here.");
            }
            Cat::IsoAccounts => {
                self.header("");
                self.item(Row {
                    title: "Code under test can read these accounts".into(),
                    detail: "Each engine's sign-in or key is handed to it inside the container, where the code you're testing also runs. The Network panel decides where anything may be sent. Use accounts you can sign out of.".into(),
                    status: Status::Warn,
                    ..Default::default()
                });
                for e in &iso.engines {
                    self.iso_account(e, &iso);
                }
                self.footer("Saved in this Mac's Keychain and used by every isolated window. Your normal windows keep this Mac's own sign-ins.");
            }
            _ => {
                let refresh = local(self, "usage", "");
                let refresh = self.button("Refresh", refresh);
                self.header_with("Isolation Accounts", vec![refresh]);
                if iso.usage_reading && iso.usage.is_empty() {
                    self.reading("usage");
                }
                for e in iso.engines.iter().filter(|e| e.account != "none") {
                    let lines = iso.usage.iter().find(|(id, ..)| *id == e.id).map(|(.., l)| l.clone()).unwrap_or_default();
                    let kind = if e.account == "api-key" { "API key" } else { "Subscription" };
                    self.rows.push(Row { kind: Kind::Subhead, title: format!("{} · {kind}", e.label), ..Default::default() });
                    if lines.is_empty() && !iso.usage_reading {
                        self.note("No usage to show for this account here.");
                    }
                    for (title, value) in lines {
                        self.info(&title, &value);
                    }
                }
                if iso.engines.iter().all(|e| e.account == "none") {
                    self.note("No isolation account yet: sign in under Accounts.");
                }
                self.footer("A subscription token draws on the same plan as that account's other sign-ins, so its limits are shared with them.");
            }
        }
    }

    /// Maps a Settings engine id (e.g. `"claude"`, `"acp:gemini"`) to its
    /// isolated container engine id, if that engine runs in the container.
    fn iso_engine_id(engine: &str) -> Option<&str> {
        let bare = engine.strip_prefix("acp:").unwrap_or(engine);
        matches!(bare, "claude" | "antigravity" | "codex" | "gemini").then_some(bare)
    }

    /// Top section on `Cat::Engine` when inside an isolated window: shows
    /// whether this engine is in the container and lets the user sign in
    /// right from Settings (without opening Terminal), with a clear warning
    /// that it applies only to isolated containers.
    fn iso_engine_section(&mut self, engine: &str, iso: &IsoInfo) {
        let Some(iso_id) = Self::iso_engine_id(engine) else { return };
        self.header("This Isolated Container");
        if iso.reading && iso.engines.is_empty() {
            self.reading("this container");
            return;
        }
        let Some(e) = iso.engines.iter().find(|e| e.id == iso_id) else { return };
        let local = |f: &mut Self, what: &str| f.local(Local::Iso(what.into(), e.id.clone()));
        let (detail, status) = match (&e.version, e.adding) {
            (_, true) => ("Being put into the container…".to_owned(), Status::Quiet),
            (Some(v), _) => (format!("Inside this container · {v}"), Status::Ok),
            (None, _) => ("Not in this container yet".to_owned(), Status::Warn),
        };
        let buttons = if e.version.is_none() && !e.adding {
            let add = local(self, "add");
            vec![self.primary("Add to Container", add)]
        } else {
            Vec::new()
        };
        let control = if e.adding { Control::Busy } else { Control::None };
        self.item(Row { title: format!("{} in Container", e.label), detail, status, control, buttons, ..Default::default() });
        self.iso_account_rows(e, iso);
        self.footer(&format!(
            "Container-only: {} and this sign-in apply only inside isolated containers (separate from this Mac's own sign-in). Code under test in this container can read this account.",
            e.label
        ));
    }

    /// Replaces `Cat::Account` for container-backed engines in an isolated
    /// window so the user can sign in directly in Settings (never Terminal),
    /// with an explicit warning that the account applies only in Isolation Mode.
    fn iso_engine_account(&mut self, engine: &str, iso: &IsoInfo) -> bool {
        let Some(iso_id) = Self::iso_engine_id(engine) else { return false };
        if iso.reading && iso.engines.is_empty() {
            self.header("");
            self.reading("this container");
            return true;
        }
        let Some(e) = iso.engines.iter().find(|e| e.id == iso_id) else { return false };
        let local = |f: &mut Self, what: &str| f.local(Local::Iso(what.into(), e.id.clone()));
        if e.version.is_none() {
            self.header("Container");
            let (detail, status, buttons, control) = if e.adding {
                ("Being put into the container…".to_owned(), Status::Quiet, Vec::new(), Control::Busy)
            } else {
                let add = local(self, "add");
                ("Add this engine to the container before signing in.".to_owned(), Status::Warn, vec![self.primary("Add to Container", add)], Control::None)
            };
            self.item(Row { title: format!("{} isn't in this container", e.label), detail, status, control, buttons, ..Default::default() });
        }
        self.iso_account(e, iso);
        self.item(Row {
            title: "Applies only to isolated containers".into(),
            detail: format!(
                "This sign-in is only for {} inside isolated containers, separate from this Mac's own account. Code under test in this container can read it — use an account you can sign out of.",
                e.label
            ),
            status: Status::Warn,
            ..Default::default()
        });
        if e.account != "none" {
            let refresh = self.local(Local::Iso("usage".into(), String::new()));
            let refresh = self.button("Refresh", refresh);
            self.header_with("Plan & Usage", vec![refresh]);
            if iso.usage_reading && iso.usage.is_empty() {
                self.reading("usage");
            } else {
                let lines = iso.usage.iter().find(|(id, ..)| *id == e.id).map(|(.., l)| l.clone()).unwrap_or_default();
                if lines.is_empty() && !iso.usage_reading {
                    self.note("No usage to show for this account here.");
                }
                for (title, value) in lines {
                    self.info(&title, &value);
                }
            }
        }
        self.footer("Saved in this Mac's Keychain for isolated windows only. Your normal windows keep this Mac's own sign-ins.");
        true
    }

    fn iso_account(&mut self, e: &IsoEngineInfo, iso: &IsoInfo) {
        self.header(&e.label);
        self.iso_account_rows(e, iso);
    }

    fn iso_account_rows(&mut self, e: &IsoEngineInfo, iso: &IsoInfo) {
        let local = |f: &mut Self, what: &str| f.local(Local::Iso(what.into(), e.id.clone()));
        let error = iso.problem.as_ref().filter(|(id, _)| *id == e.id).map(|(_, p)| p.clone()).unwrap_or_default();
        if let Some(run) = iso.signing_in.as_ref().filter(|s| s.engine == e.id) {
            let open = local(self, "open");
            let cancel = local(self, "cancel");
            let mut buttons = Vec::new();
            if !run.url.is_empty() {
                buttons.push(self.button("Open Again", open));
            }
            buttons.push(self.button("Cancel", cancel));
            let detail = if run.url.is_empty() { "Starting the sign-in in the container…" } else { "Finish signing in in your browser. Korupsi saves the account when it's done." };
            self.item(Row { title: "Signing in…".into(), detail: detail.into(), control: Control::Busy, buttons, error, ..Default::default() });
            if run.wants_code {
                let submit = local(self, "code");
                self.field("Code from the browser", "iso.code", "Paste the code the page shows", Some(submit));
                let send = self.primary("Send Code", submit);
                self.with_buttons("", "If the page shows a code instead of finishing by itself, paste it here.", vec![send]);
            }
            if !run.screen.trim().is_empty() {
                self.item(Row { detail: run.screen.clone(), mono: true, ..Default::default() });
            }
            return;
        }
        match e.account.as_str() {
            "subscription" | "api-key" => {
                let (title, detail) = if e.account == "subscription" {
                    ("Signed in with a subscription".to_owned(), "Its own sign-in, in this Mac's Keychain. Handed only to engines in isolated containers.".to_owned())
                } else {
                    (format!("API key {}", e.masked), "In this Mac's Keychain; handed to the engine in the container as its environment.".to_owned())
                };
                let mut buttons = Vec::new();
                if e.subscription {
                    let replace = local(self, "signin");
                    buttons.push(self.button("Replace…", replace));
                }
                let out = local(self, "signout");
                buttons.push(Button { destructive: true, ..self.button("Sign Out", out) });
                self.item(Row { title, detail, status: Status::Ok, buttons, error, ..Default::default() });
            }
            _ => {
                let mut buttons = Vec::new();
                if e.subscription {
                    let sign_in = local(self, "signin");
                    buttons.push(self.primary("Sign In…", sign_in));
                }
                self.item(Row { title: "Not signed in".into(), detail: if e.subscription { "Sign in with a subscription (your browser opens), or use an API key.".into() } else { "Paste an API key.".into() }, status: Status::Warn, buttons, error, ..Default::default() });
            }
        }
        if e.account != "subscription" || self.page.drafts.contains_key(&format!("iso.key.{}", e.id)) {
            let save = local(self, "key");
            self.rows.push(Row {
                kind: Kind::Item,
                enabled: true,
                title: "API key".into(),
                control: Control::Secure,
                value: self.page.draft(&format!("iso.key.{}", e.id)),
                key: format!("iso.key.{}", e.id),
                placeholder: "Paste a key".into(),
                cmd: save,
                ..Default::default()
            });
        }
    }

    fn app_plugins(&mut self, app: &AppInfo) {
        let open = self.local(Local::OpenPluginsFolder);
        let b = self.button("Open Folder", open);
        let n = app.plugins.len();
        self.header_with(&if n == 1 { "1 Plugin".to_owned() } else { format!("{n} Plugins") }, vec![b]);
        if app.plugins.is_empty() {
            self.note("No plugins installed.");
        }
        for (name, kind, detail) in &app.plugins {
            self.item(Row { title: name.clone(), detail: detail.clone(), value: kind.clone(), ..Default::default() });
        }
        self.footer(&format!(
            "Plugins add panels, themes and languages to Korupsi. A plugin that adds a panel runs in its own process, and only with the access you allow. Installed in {}.",
            app.plugins_dir
        ));
    }

    // ── Claude Code and the other engines ────────────────────────────────

    fn settings_pane(&mut self, cat: Cat, s: &Value) {
        let key = match cat {
            Cat::Model => "model",
            Cat::Permissions => "permissions",
            Cat::Mcp => "mcp",
            Cat::Account => "account",
            _ => return,
        };
        let v = &s[key];
        if v.is_null() {
            return self.elsewhere(&text(&s["engineLabel"]));
        }
        if s["engine"].as_str().is_some_and(|e| e != "claude") {
            self.elsewhere(&text(&s["engineLabel"]));
        }
        match cat {
            Cat::Model => self.model(v),
            Cat::Permissions => self.permissions(v),
            Cat::Mcp => self.mcp(v),
            _ => self.account(v),
        }
    }

    /// Claude Code's settings, shown from another engine's chat.
    fn elsewhere(&mut self, engine: &str) {
        self.header("");
        let new = self.leave("engine:claude");
        let buttons = vec![self.button("New Claude Code Chat", new)];
        self.with_buttons(&format!("This chat runs on {engine}"), "Claude Code's settings apply to Claude Code chats.", buttons);
    }

    fn model(&mut self, v: &Value) {
        self.header("Model");
        let model = plain("model:{v}");
        self.picker("Model", "", &options(&v["models"]), &text(&v["model"]), model);
        let efforts = options(&v["efforts"]);
        if !efforts.is_empty() {
            let effort = plain("effort:{v}");
            self.picker("Effort", "More thinking: better answers, slower and costlier", &efforts, &text(&v["effort"]), effort);
        }
        if v["fast"].is_object() {
            let on = flag(&v["fast"]["on"]);
            let why = v["fast"]["unavailable"].as_str();
            let detail = why.filter(|_| !on).unwrap_or("Faster replies from the same model, billed as extra usage");
            let c = self.act("fast_mode");
            self.toggle("Fast mode", detail, on, on || why.is_none(), c);
        }
        self.footer("A change applies from the next message; the chat goes on.");

        let g = &v["graph"];
        let off = !flag(&g["available"]) || !flag(&g["workspace"]);
        let building = flag(&g["building"]);
        self.header("Code Review Graph");
        let status = g["status"].as_str().map(str::to_owned).unwrap_or_else(|| {
            if flag(&g["available"]) { "Ready to build".into() } else { "code-review-graph CLI not found".into() }
        });
        if building {
            self.item(Row { title: status, detail: "Building…".into(), control: Control::Busy, ..Default::default() });
        } else {
            let (u, b) = (self.act("update_graph"), self.act("build_graph"));
            let buttons = vec![Button { enabled: !off, ..self.button("Update", u) }, Button { enabled: !off, ..self.primary("Build", b) }];
            self.item(Row { title: status, status: if flag(&g["available"]) { Status::Quiet } else { Status::Warn }, buttons, ..Default::default() });
        }
        let reg = self.act("register_graph_mcp");
        let buttons = vec![Button { enabled: !off && !building, ..self.button("Register MCP", reg) }];
        self.with_buttons("MCP server", "So Claude Code can query the graph", buttons);
        self.footer("A map of functions, dependencies and tests (.code-review-graph), so Claude Code finds its way with fewer tokens.");
    }

    fn permissions(&mut self, v: &Value) {
        let in_chat = v["inChat"].as_bool().unwrap_or(true);
        let unavailable = v["unavailable"].as_str().map(str::to_owned);
        let modes: Vec<(String, String)> =
            v["modes"].as_array().into_iter().flatten().map(|m| (text(&m["id"]), text(&m["label"]))).collect();
        let detail = |id: &str| {
            v["modes"].as_array().into_iter().flatten().find(|m| m["id"] == id).map(|m| text(&m["detail"])).unwrap_or_default()
        };
        self.header("Mode");
        let (mode, initial) = (text(&v["mode"]), text(&v["initial"]));
        if in_chat {
            let c = plain("mode:{v}");
            self.picker("This chat", &detail(&mode), &modes, &mode, c);
        }
        let c = plain("initial_mode:{v}");
        self.picker("New chats start in", &detail(&initial), &modes, &initial, c);
        let bypass = plain("allow_bypass:{v}");
        let c = self.cmd(bypass);
        CHOICES.with(|m| m.borrow_mut().insert(c, vec!["off".into(), "on".into()]));
        self.toggle("Offer Bypass Permissions", "Everything runs unasked. Only in sandboxes or throwaway machines.", flag(&v["allowBypass"]), true, c);
        self.footer("Each chat keeps the mode it was last in. These two are saved in your settings.json (makelarCode.claude.initialPermissionMode, allowDangerouslySkipPermissions).");

        // Rules
        let loading = flag(&v["rulesLoading"]);
        let r = self.act("rules_refresh");
        let refresh = Button { enabled: in_chat && !loading && unavailable.is_none(), ..self.button("Refresh", r) };
        self.header_with("Rules", vec![refresh]);
        self.outcome(&v["rulesMessage"]);
        match v["rules"].as_array() {
            Some(rules) => {
                if rules.is_empty() {
                    self.note("No rules yet.");
                }
                for (kind, label) in options(&v["behaviors"]) {
                    let group: Vec<&Value> = rules.iter().filter(|r| r["behavior"] == kind.as_str()).collect();
                    if group.is_empty() {
                        continue;
                    }
                    self.rows.push(Row { kind: Kind::Subhead, title: label, enabled: true, ..Default::default() });
                    for item in group {
                        let rule = text(&item["rule"]);
                        let mut buttons = Vec::new();
                        if flag(&item["editable"]) {
                            let c = self.act(format!("rule_remove:{}", int(&item["n"])));
                            buttons.push(Button { enabled: !loading, ..self.button("Remove", c) });
                        }
                        let copy = self.local(Local::Copy(rule.clone()));
                        let menu = vec![self.button("Copy Rule", copy)];
                        let detail = [text(&item["description"]), text(&item["source"])].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ");
                        self.item(Row { title: rule, detail, mono: true, buttons, menu, ..Default::default() });
                    }
                }
            }
            None if loading => self.reading("the rules"),
            None if !in_chat => self.note("Start a Claude Code chat to view and edit live permission rules."),
            None => {
                let t = unavailable.clone().unwrap_or_else(|| "Claude Code lists the rules once it's running.".into());
                self.note(&t);
            }
        }
        self.footer("Matching tool calls are allowed, asked about or blocked without a prompt. Always Allow adds rules here.");

        // Add a Rule
        self.header("Add a Rule");
        let add = self.submit("rule_add", &[("rule_text", "rule_text"), ("rule_behavior", "rule_behavior"), ("rule_destination", "rule_destination")], &["rule_text"], false);
        self.field("Rule", "rule_text", "Bash(npm test:*) or WebFetch(domain:docs.rs)", Some(add));
        self.draft_picker("Kind", "rule_behavior", &options(&v["behaviors"]), "allow");
        self.draft_picker("Save in", "rule_destination", &options(&v["destinations"]), "localSettings");
        // The defaults go out with the action even when never picked.
        self.page.drafts.entry("rule_behavior".into()).or_insert_with(|| "allow".into());
        self.page.drafts.entry("rule_destination".into()).or_insert_with(|| "localSettings".into());
        let ok = in_chat && self.filled("rule_text") && !loading && unavailable.is_none();
        let b = vec![Button { enabled: ok, ..self.primary("Add Rule", add) }];
        self.with_buttons("", "", b);

        // Sandbox
        let sb = &v["sandbox"];
        if sb.is_object() {
            self.header("Sandbox");
            if !flag(&sb["supported"]) {
                self.note("Not available on this computer.");
            } else if flag(&sb["locked"]) {
                self.item(Row { title: "Set by your organization's settings.".into(), status: Status::Quiet, ..Default::default() });
            } else {
                let c = plain("sandbox_set:{v}");
                self.picker("Mode", "", &options(&sb["modes"]), &text(&sb["mode"]), c);
                let c = self.act("sandbox_fallback");
                self.toggle("Run outside it when needed", "Commands that can't run sandboxed may run outside it, asking first.", flag(&sb["fallback"]), true, c);
                let excluded: Vec<String> = sb["excluded"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_owned)).collect();
                if !excluded.is_empty() {
                    self.info("Always outside", &excluded.join(", "));
                }
                let add = self.submit("sandbox_exclude", &[("sandbox_command", "sandbox_command")], &["sandbox_command"], false);
                self.field("Command to run outside the sandbox", "sandbox_command", "e.g. docker", Some(add));
                let b = vec![Button { enabled: self.filled("sandbox_command"), ..self.button("Add", add) }];
                self.with_buttons("", "", b);
            }
            for p in sb["problems"].as_array().cloned().unwrap_or_default() {
                self.item(Row { title: text(&p), status: Status::Warn, ..Default::default() });
            }
            self.footer("Runs Bash commands with limited file and network access.");
        }
    }

    fn mcp(&mut self, v: &Value) {
        let live = flag(&v["live"]);
        let servers = v["servers"].as_array().cloned().unwrap_or_default();
        let r = self.act("mcp_refresh");
        let refresh = Button { enabled: !flag(&v["loading"]) && v["unavailable"].is_null(), ..self.button("Refresh", r) };
        let imp = self.act("mcp_import_agents");
        let import = self.button("Import", imp);
        self.header_with(&if servers.len() == 1 { "1 Server".to_owned() } else { format!("{} Servers", servers.len()) }, vec![import, refresh]);
        self.outcome(&v["message"]);
        if servers.is_empty() {
            self.note(if flag(&v["loading"]) { "Reading the servers…" } else { "No MCP servers configured yet." });
        }
        for srv in &servers {
            let name = text(&srv["name"]);
            let st = text(&srv["status"]);
            let (status, words) = match st.as_str() {
                "connected" => (Status::Ok, "Connected"),
                "failed" => (Status::Error, "Failed"),
                "needs-auth" => (Status::Warn, "Needs sign-in"),
                "pending" => (Status::Quiet, "Connecting"),
                "disabled" => (Status::Quiet, "Disabled"),
                _ => (Status::Quiet, "Configured"),
            };
            let tools = int(&srv["tools"]);
            let remote = flag(&srv["remote"]);
            let disabled = st == "disabled";
            let mut buttons = Vec::new();
            if live && st == "needs-auth" && remote {
                let c = self.act(format!("mcp_auth:{name}"));
                buttons.push(self.primary("Sign In", c));
            }
            let mut menu = Vec::new();
            if live && !disabled {
                let c = self.act(format!("mcp_reconnect:{name}"));
                menu.push(self.button("Reconnect", c));
            }
            if live && remote {
                let (a, b) = (self.act(format!("mcp_auth:{name}")), self.act(format!("mcp_clear_auth:{name}")));
                menu.push(self.button("Sign In…", a));
                menu.push(self.button("Sign Out", b));
            }
            let copy = self.local(Local::Copy(text(&srv["target"])));
            menu.push(self.button("Copy Command", copy));
            if flag(&srv["removable"]) {
                let scope = text(&srv["scope"]);
                let c = self.confirmed(
                    format!("remove_mcp:{scope}:{name}"),
                    format!("Remove “{name}”?"),
                    &format!("Claude Code stops using this server. Its entry is removed from the {scope} configuration."),
                    "Remove",
                    true,
                );
                menu.push(Button { destructive: true, ..self.button("Remove…", c) });
            }
            let toggle = self.act(format!("mcp_toggle:{name}"));
            self.item(Row {
                title: format!("{name}   {} · {}", text(&srv["scope"]).to_uppercase(), text(&srv["transport"])),
                detail: format!("{}\n{}", text(&srv["target"]), if tools > 0 { format!("{words} · {tools} tools") } else { words.into() }),
                error: text(&srv["error"]),
                status,
                control: if live { Control::Toggle } else { Control::None },
                on: !disabled,
                cmd: toggle,
                buttons,
                menu,
                ..Default::default()
            });
        }
        self.footer(if live { "Tools and data sources Claude Code connects to, with their status." } else { "From your configuration. Status appears once Claude Code reports it." });

        // Add a Server
        let transport = Some(text(&v["transport"])).filter(|t| !t.is_empty()).unwrap_or_else(|| "stdio".into());
        self.header("Add a Server");
        self.field("Name", "mcp_name", "memory, sentry", None);
        let types = [("stdio", "Command"), ("http", "HTTP"), ("sse", "SSE")].map(|(v, l)| (v.to_owned(), l.to_owned()));
        let c = chosen_cmd("mcp_transport");
        self.picker("Type", "", &types, &transport, c);
        if transport == "stdio" {
            self.field("Command", "mcp_cmd", "npx, uvx", None);
            self.field("Arguments", "mcp_args", "-y @modelcontextprotocol/server-memory", None);
        } else {
            self.field("Address", "mcp_url", "https://mcp.sentry.dev/mcp", None);
            self.field("Headers", "mcp_headers", "Optional: Authorization: Bearer …; X-Key: …", None);
        }
        let scopes = [("local", "This project, only me"), ("project", "This project, shared (.mcp.json)"), ("user", "All projects")].map(|(v, l)| (v.to_owned(), l.to_owned()));
        self.draft_picker("Scope", "mcp_scope", &scopes, "local");
        self.page.drafts.entry("mcp_scope".into()).or_insert_with(|| "local".into());
        let add = self.cmd(Cmd::Plugin {
            action: "add_mcp".into(),
            values: vec![
                ("mcp_name".into(), Src::Draft("mcp_name".into())),
                ("mcp_transport".into(), Src::Text(transport.clone())),
                ("mcp_cmd".into(), Src::Draft("mcp_cmd".into())),
                ("mcp_args".into(), Src::Draft("mcp_args".into())),
                ("mcp_url".into(), Src::Draft("mcp_url".into())),
                ("mcp_headers".into(), Src::Draft("mcp_headers".into())),
                ("mcp_scope".into(), Src::Draft("mcp_scope".into())),
            ],
            leave: false,
            clear: ["mcp_name", "mcp_cmd", "mcp_args", "mcp_url", "mcp_headers"].map(String::from).to_vec(),
            confirm: None,
        });
        let ok = self.filled("mcp_name") && self.filled(if transport == "stdio" { "mcp_cmd" } else { "mcp_url" });
        let b = vec![Button { enabled: ok, ..self.primary("Add Server", add) }];
        self.with_buttons("", "", b);
        self.footer("A command it starts (stdio), or an address it connects to (HTTP, SSE). Servers that use OAuth need no headers: add, then choose Sign In.");
    }

    fn account(&mut self, v: &Value) {
        let signed_in = flag(&v["signedIn"]);
        self.header("Anthropic Account");
        self.item(Row {
            title: "Account".into(),
            value: if signed_in { text(&v["identity"]) } else { "Not signed in".into() },
            status: if signed_in { Status::Ok } else { Status::Quiet },
            ..Default::default()
        });
        let again = self.act("refresh_auth");
        if signed_in {
            let out = self.confirmed("auth_logout", "Sign out of your Anthropic account?".into(), "Claude Code chats stop until you sign in again.", "Sign Out", false);
            let b = vec![self.button("Check Again", again), self.button("Sign Out…", out)];
            self.with_buttons("", "", b);
        } else if flag(&v["offers"]["login"]) {
            let (ai, console) = (self.act("auth_login_claudeai"), self.act("auth_login_console"));
            let b = vec![self.button("Check Again", again), self.button("Console…", console), self.primary("Sign In in Terminal…", ai)];
            self.with_buttons("", "", b);
        }
        if !signed_in {
            self.footer("Signing in opens Terminal: Claude Code signs you in itself, and Makelar never sees your sign-in.");
        }

        let plan = &v["plan"];
        self.header("Plan & Usage");
        let name = text(&plan["name"]);
        self.info("Plan", if name.is_empty() { "—" } else { &name });
        self.info("5-hour limit", &text(&plan["fiveHour"]));
        self.info("Weekly limit", &text(&plan["weekly"]));
        let mut b = Vec::new();
        if flag(&v["offers"]["usage"]) {
            let c = self.local(Local::Sheet("usage".into()));
            b.push(self.button("Usage Details…", c));
        }
        if flag(&plan["refreshing"]) {
            self.item(Row { title: "Refreshing…".into(), control: Control::Busy, buttons: b, ..Default::default() });
        } else {
            let c = self.act("refresh_usage");
            b.push(self.button("Refresh", c));
            self.with_buttons("", "", b);
        }
        self.footer(&text(&plan["footer"]));

        if flag(&v["offers"]["remote"]) {
            let url = v["remote"]["url"].as_str().map(str::to_owned);
            self.header("Remote Control");
            let c = self.act("remote_toggle");
            let detail = if url.is_none() { "Off" } else { "On: this chat can be continued from claude.ai or the Claude app" };
            self.toggle("Remote Control", detail, url.is_some(), url.is_some() || flag(&v["remote"]["available"]), c);
            if let Some(url) = url {
                let open = self.act(format!("open_url:{url}"));
                let b = vec![self.button("Open", open)];
                self.with_buttons("Address", &url, b);
            }
            self.footer("Continue this chat from claude.ai or the Claude app while it runs here.");
        }

        let chrome = &v["chrome"];
        if chrome.is_object() {
            let (allowed, installed, connected) = (flag(&chrome["allowed"]), flag(&chrome["installed"]), flag(&chrome["connected"]));
            let state = if !allowed {
                "Not available for this account."
            } else if !installed {
                "The Chrome extension isn't installed."
            } else if connected {
                "Connected."
            } else {
                "Installed, not connected."
            };
            self.header("Claude in Chrome");
            let mut b = Vec::new();
            if allowed && !installed {
                let c = self.act(format!("open_url:{}", text(&chrome["installUrl"])));
                b.push(self.button("Install Extension", c));
            }
            if installed && !connected {
                if let Some(url) = chrome["reconnectUrl"].as_str() {
                    let c = self.act(format!("open_url:{url}"));
                    b.push(self.button("Reconnect", c));
                }
            }
            self.item(Row { title: "Status".into(), detail: state.into(), status: if connected { Status::Ok } else { Status::Quiet }, buttons: b, ..Default::default() });
            if allowed {
                let c = self.act("chrome_default");
                self.toggle("Use by default", "", flag(&chrome["byDefault"]), true, c);
            }
            self.footer("Lets Claude browse and test pages in your Chrome.");
        }

        let design = &v["design"];
        self.header("Claude Design");
        if let Some(url) = design["url"].as_str() {
            self.note("Finish signing in in your browser; paste a code if the page shows one.");
            let submit = self.submit("design_code", &[("design_code", "design_code")], &["design_code"], false);
            self.field("Code", "design_code", "Code from the sign-in page", Some(submit));
            let open = self.act(format!("open_url:{url}"));
            let b = vec![self.button("Open Page Again", open), Button { enabled: self.filled("design_code"), ..self.primary("Submit", submit) }];
            self.with_buttons("", "", b);
        } else if design["signedIn"] == true {
            self.item(Row { title: "Account".into(), value: "Signed in".into(), status: Status::Ok, ..Default::default() });
        } else {
            let c = self.act("design_sign_in");
            let b = vec![self.button("Sign In", c)];
            self.with_buttons("Account", "", b);
        }
        self.footer("Sign in to use Claude Design from Claude Code.");

        for section in v["status"].as_array().cloned().unwrap_or_default() {
            self.header(&text(&section["title"]));
            for row in section["rows"].as_array().cloned().unwrap_or_default() {
                self.info(&text(&row[0]), &text(&row[1]));
            }
        }
    }

    /// Antigravity's Account & Plan: the Google sign-in, the Gemini API
    /// key, the plan's usage and the Cloud project it bills to.
    fn agy_account(&mut self, v: &Value) {
        let signed_in = flag(&v["signedIn"]);
        let login_url = v["loginUrl"].as_str().map(str::to_owned);

        self.header("Google Account");
        let (value, detail, state) = if signed_in {
            let version = text(&v["version"]);
            let version = if version.is_empty() || version.starts_with("agy") { version } else { format!("agy {version}") };
            (text(&v["account"]), version, Status::Ok)
        } else if login_url.is_some() {
            ("Waiting for Google…".into(), String::new(), Status::Quiet)
        } else if !flag(&v["installed"]) {
            ("Antigravity isn't installed".into(), String::new(), Status::Warn)
        } else {
            ("Not signed in".into(), String::new(), Status::Quiet)
        };
        self.item(Row { title: "Account".into(), value, detail, status: state, ..Default::default() });
        let again = self.act("engine_refresh");
        if let Some(url) = &login_url {
            self.note("1. Sign in with Google in your browser.\n2. Copy the code Google shows.\n3. Paste it here within a minute.");
            let submit = self.submit("agy_code", &[("agy_code", "agy_code")], &["agy_code"], false);
            self.field("Code", "agy_code", "Code from Google's sign-in page", Some(submit));
            let (cancel, open) = (self.act("agy_cancel_sign_in"), self.act(format!("open_url:{url}")));
            let b = vec![self.button("Cancel", cancel), self.button("Open Page Again", open), Button { enabled: self.filled("agy_code"), ..self.primary("Submit", submit) }];
            self.with_buttons("", "", b);
        } else if signed_in && flag(&v["apiKey"]) {
            let b = vec![self.button("Check Again", again)];
            self.with_buttons("", "", b);
        } else if signed_in {
            let out = self.confirmed("agy_sign_out", "Sign Antigravity out of Google?".into(), "Antigravity chats stop until you sign in again.", "Sign Out", false);
            let b = vec![self.button("Check Again", again), self.button("Sign Out…", out)];
            self.with_buttons("", "", b);
        } else if !flag(&v["installed"]) {
            let get = self.act("open_url:https://antigravity.google/cli");
            let b = vec![self.button("Check Again", again), self.primary("Get Antigravity…", get)];
            self.with_buttons("", "", b);
        } else {
            let sign_in = self.act("engine_sign_in:antigravity");
            let b = vec![self.button("Check Again", again), self.primary("Sign In with Google…", sign_in)];
            self.with_buttons("", "", b);
        }
        self.footer(if flag(&v["apiKey"]) {
            "Antigravity runs on the Gemini API key below; the Google sign-in isn't used."
        } else if signed_in {
            "Antigravity uses this Google account's plan and limits. Google's terms don't allow a personal Google AI plan in other apps: a Gemini API key is the supported way."
        } else {
            "Opens Google in your browser. Google then shows a code to paste here. Google's terms don't allow a personal Google AI plan in other apps: a Gemini API key is the supported way."
        });

        self.header("Gemini API Key");
        if flag(&v["apiKey"]) {
            self.item(Row { title: "Gemini API key".into(), value: "Saved in the keychain".into(), status: Status::Ok, ..Default::default() });
            let remove = self.confirmed("agy_key_remove", "Remove the Gemini API key?".into(), "Antigravity uses the Google sign-in again.", "Remove", true);
            let b = vec![self.button("Remove…", remove)];
            self.with_buttons("", "", b);
        } else {
            let save = self.submit("agy_key_save", &[("agy_key", "agy_key")], &["agy_key"], false);
            self.field("Gemini API key", "agy_key", "Paste from Google AI Studio", Some(save));
            if let Some(r) = self.rows.last_mut() {
                r.control = Control::Secure;
            }
            let b = vec![Button { enabled: self.filled("agy_key"), ..self.primary("Save", save) }];
            self.with_buttons("", "", b);
        }
        self.footer("Billed to the key's Google Cloud project, not your Google AI plan. Kept in the keychain and given to agy for each chat only. Get one at aistudio.google.com/apikey.");

        let usage = &v["usage"];
        if usage.is_object() {
            self.agy_usage(usage, flag(&v["settings"]["creditOverages"]));
        }

        let agy = &v["settings"];
        if agy.is_object() {
            self.header("Google Cloud Billing");
            let saved = text(&agy["gcp"]);
            self.page.drafts.entry("agy_gcp".into()).or_insert(saved.clone());
            let save = self.submit("agy_gcp", &[("agy_gcp", "agy_gcp")], &[], false);
            self.field("Google Cloud project", "agy_gcp", "Optional, e.g. my-project-id", Some(save));
            let b = vec![Button { enabled: self.page.draft("agy_gcp") != saved, ..self.button("Save", save) }];
            self.with_buttons("", "", b);
            self.footer("Only for billing through Google Cloud. Leave it empty to use your Google account's plan.");
        }
    }

    /// Antigravity's Model & Reasoning: the model, its context window and
    /// the Orchestrator's two models.
    fn agy_model(&mut self, v: &Value) {
        self.header("Model");
        let c = chosen_cmd("agy_model");
        self.picker("Model", "", &options(&v["models"]), &text(&v["model"]), c);
        let c = chosen_cmd("agy_window");
        self.picker("Context window", "Antigravity doesn't report it: set it to see how full a chat is.", &options(&v["windows"]), &text(&v["window"]), c);
        self.footer("The Orchestrator models plan with a larger model and hand the work to a faster one. A change applies from the next message.");

        let agy = &v["settings"];
        if agy.is_object() {
            self.header("Orchestrator");
            let c = chosen_cmd("agy_planner");
            self.picker("Planner", "Plans and reviews.", &options(&agy["roles"]), &text(&agy["planner"]), c);
            let c = chosen_cmd("agy_executor");
            self.picker("Executor", "Does the work.", &options(&agy["roles"]), &text(&agy["executor"]), c);
            self.footer("Used when the model is an Orchestrator. Shared with agy in the terminal (its /model); applies from the next message.");
        }
    }

    /// Antigravity's own permission settings (Claude Code's rules follow,
    /// from the plugin).
    fn agy_permissions(&mut self, v: &Value) {
        let agy = &v["settings"];
        if agy.is_object() {
            self.header("Mode");
            let c = chosen_cmd("agy_agent_mode");
            self.picker("Agent mode", "Auto approves edits and safe commands, and still asks before irreversible ones.", &options(&agy["agentModes"]), &text(&agy["agentMode"]), c);
            let c = chosen_cmd("agy_tool_permission");
            self.picker("Tool permission", "Strict asks before every edit, in any mode.", &options(&agy["toolPermissions"]), &text(&agy["toolPermission"]), c);
            let c = chosen_cmd("agy_artifact_review");
            self.picker("Plans and artifacts", "", &options(&agy["artifactReviews"]), &text(&agy["artifactReview"]), c);
            let c = self.cmd(chosen_bool("agy_non_workspace"));
            self.toggle("Access files outside the workspace", "", flag(&agy["nonWorkspaceAccess"]), true, c);
            let c = self.cmd(chosen_bool("agy_sandbox"));
            self.toggle("Run commands in a terminal sandbox", "", flag(&agy["terminalSandbox"]), true, c);
            self.footer("Shared with agy in the terminal; applies from the next message.");
        }
    }

    /// What's left for Antigravity's Engine page: how it takes messages.
    fn agy_behavior(&mut self, v: &Value) {
        let agy = &v["settings"];
        if agy.is_object() {
            self.header("Input");
            let c = chosen_cmd("agy_queued");
            self.picker("Messages sent while it works", "Queue holds a follow-up until the turn ends; Send Immediately interrupts the agent.", &options(&agy["queuedMessagesModes"]), &text(&agy["queuedMessages"]), c);
            let c = self.cmd(chosen_bool("agy_show_thinking"));
            self.toggle("Show the model's thinking", "", flag(&agy["showThinking"]), true, c);
            self.footer("Shared with agy in the terminal; applies from the next message.");
        }
    }

    /// The skills agy loads here, by where they come from; Open shows the
    /// SKILL.md.
    fn agy_skills(&mut self, v: &Value) {
        let skills = v["skills"].as_array().cloned().unwrap_or_default();
        let scopes = [
            ("workspace", "This Workspace", "In .agents/skills/<name>/SKILL.md, from this folder up to the repository's root. A workspace skill replaces a global one of the same name."),
            ("global", "Global", "In ~/.gemini/config/skills and ~/.agents/skills: every workspace gets these."),
            ("plugin", "Plugins", "From the plugins installed with agy plugin install."),
            ("builtin", "Built-in", ""),
        ];
        for (id, title, footer) in scopes {
            let found: Vec<&Value> = skills.iter().filter(|k| k["scope"] == id).collect();
            if found.is_empty() && (id == "plugin" || id == "builtin") {
                continue;
            }
            let title = format!("Skills: {title}");
            if id == "workspace" {
                let refresh = self.act("agy_skills_refresh");
                let b = vec![self.button("Refresh", refresh)];
                self.header_with(&title, b);
            } else {
                self.header(&title);
            }
            if found.is_empty() {
                self.note("None yet.");
            }
            for k in found {
                let name = match k["plugin"].as_str() {
                    Some(plugin) => format!("{} · {plugin}", text(&k["name"])),
                    None => text(&k["name"]),
                };
                let open = self.leave(format!("open_any:{}", text(&k["path"])));
                let b = vec![self.button("Open", open)];
                self.with_buttons(&name, &text(&k["description"]), b);
            }
            if id == "workspace" && !flag(&v["hasWorkspace"]) {
                self.footer("Open a folder to see its skills.");
            } else {
                self.footer(footer);
            }
        }
    }

    /// The quota per model family and the AI credits, as Antigravity's own
    /// Settings ▸ Models.
    fn agy_usage(&mut self, usage: &Value, overages: bool) {
        let refresh = self.act("agy_usage_refresh");
        if let Some(error) = usage["error"].as_str() {
            self.header("Usage");
            self.item(Row { title: "Quota".into(), detail: error.into(), status: Status::Warn, ..Default::default() });
            let b = vec![self.button("Refresh", refresh)];
            return self.with_buttons("", "", b);
        }
        let groups = usage["groups"].as_array().cloned().unwrap_or_default();
        if groups.is_empty() {
            self.header("Usage");
            return self.item(Row { title: "Quota".into(), value: "Asking Antigravity…".into(), status: Status::Quiet, ..Default::default() });
        }
        for group in &groups {
            self.header(&text(&group["name"]));
            for limit in group["limits"].as_array().into_iter().flatten() {
                let percent = limit["percent"].as_u64().unwrap_or(0);
                let status = if percent == 0 { Status::Error } else if percent <= 20 { Status::Warn } else { Status::Ok };
                self.item(Row { title: text(&limit["title"]), detail: text(&limit["detail"]), value: format!("{percent}%"), status, ..Default::default() });
            }
        }
        let b = vec![Button { enabled: !flag(&usage["loading"]), ..self.button("Refresh", refresh) }];
        self.with_buttons("", "", b);

        self.header("Model Credits");
        let credits = usage["credits"].as_str().unwrap_or("—").to_string();
        self.item(Row { title: "AI credits remaining".into(), value: credits, ..Default::default() });
        let c = self.cmd(chosen_bool("agy_credits"));
        self.toggle("Enable AI credit overages", "", overages, true, c);
        if let Some(url) = usage["upgradeUrl"].as_str() {
            let open = self.act(format!("open_url:{url}"));
            let b = vec![self.button("Get More Credits…", open)];
            self.with_buttons("", "", b);
        }
        self.footer("When on, Antigravity uses your AI credits once you're out of quota. It always uses the quota first.");
    }

    fn makelar(&mut self, v: &Value) {
        if v.is_null() {
            self.header("");
            return self.note("Makelar's settings couldn't be read.");
        }
        self.header("Connections");
        let list = v["connections"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            self.note("No connections yet. Add one below.");
        }
        for conn in &list {
            let name = text(&conn["name"]);
            let mut buttons = Vec::new();
            let in_use = flag(&conn["inUse"]);
            if !in_use {
                let c = self.act(format!("mk_conn_use:{name}"));
                buttons.push(self.button("Use", c));
            }
            let rm = self.confirmed(format!("mk_conn_remove:{name}"), format!("Remove “{name}”?"), "Its API key is removed from the keychain too.", "Remove", true);
            buttons.push(Button { destructive: true, ..self.button("Remove…", rm) });
            self.item(Row {
                title: name,
                detail: text(&conn["summary"]),
                value: if in_use { "In Use".into() } else { String::new() },
                status: if in_use { Status::Ok } else { Status::None },
                buttons,
                ..Default::default()
            });
        }
        self.footer("Makelar runs Grok Build on the connection in use. Connections are shared by every workspace.");

        // The form starts as the connection in use (and follows it).
        let form = &v["form"];
        let published = [("mk_name", "name"), ("mk_api_type", "apiType"), ("mk_base_url", "baseUrl"), ("mk_model", "model")]
            .map(|(k, f)| (k, if f == "apiType" { form[f].as_str().unwrap_or("openai").to_owned() } else { text(&form[f]) }));
        let seen = published.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join("\u{1}");
        if self.page.drafts.get("mk__seen") != Some(&seen) {
            for (k, val) in &published {
                self.page.drafts.insert(k.to_string(), val.clone());
            }
            self.page.drafts.insert("mk__seen".into(), seen);
        }
        self.header("Connection");
        let save = self.submit(
            "mk_conn_save",
            &[("mk_name", "mk_name"), ("mk_api_type", "mk_api_type"), ("mk_base_url", "mk_base_url"), ("mk_model", "mk_model"), ("mk_api_key", "mk_api_key")],
            &["mk_api_key"],
            false,
        );
        self.field("Name", "mk_name", "DeepSeek, BytePlus Ark, Local Ollama", None);
        self.draft_picker("Protocol", "mk_api_type", &options(&v["apiTypes"]), "openai");
        self.field("Base URL", "mk_base_url", "https://api.deepseek.com/v1", None);
        self.field("Model ID", "mk_model", "deepseek-v4, gpt-5, claude-sonnet-5", None);
        let key_prompt = if flag(&v["keySaved"]) { "Saved in the keychain · paste to replace" } else { "Not set" };
        self.field("API Key", "mk_api_key", key_prompt, Some(save));
        if let Some(r) = self.rows.last_mut() {
            r.control = Control::Secure;
        }
        let new = self.cmd(Cmd::Plugin { action: "mk_conn_new".into(), values: Vec::new(), leave: false, clear: ["mk_name", "mk_base_url", "mk_model", "mk_api_key"].map(String::from).to_vec(), confirm: None });
        let b = vec![self.button("New Connection", new), Button { enabled: self.filled("mk_name"), ..self.primary("Save Connection", save) }];
        self.with_buttons("", "", b);
        self.footer("Saving makes it the one in use. The key is kept in the system keychain, never in a settings file; leave it empty to keep the saved one.");

        self.header("Behavior");
        let c = chosen_cmd("mk_approval");
        self.picker("Edits and commands", "", &options(&v["approvals"]), &text(&v["approval"]), c);
        let thinkings: Vec<(String, String)> = v["thinkings"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).map(|t| (t.to_owned(), capitalized(t))).collect();
        let c = chosen_cmd("mk_thinking");
        self.picker("Thinking", "", &thinkings, &text(&v["thinking"]), c);
        let c = self.cmd(Cmd::Plugin { action: "mk_ask_user".into(), values: vec![("mk_ask_user".into(), Src::ChosenBool)], leave: false, clear: Vec::new(), confirm: None });
        self.toggle("Ask clarifying questions", "", flag(&v["askUser"]), true, c);
        self.footer("Changes apply from the next message; the chat goes on.");
    }

    /// Settings ▸ Engine for `id`: ready or what's missing, whether the
    /// engine menu offers it, and how it starts (`makelarCode.<engine>.path`,
    /// `.customFlags`, `.environmentVariables`; the plugin's `engine::config`).
    /// Antigravity and Makelar keep their own screens below.
    fn engine_page(&mut self, id: &str, s: &Value) {
        let Some(e) = s["engineConfigs"].as_array().and_then(|l| l.iter().find(|e| e["id"] == id)).cloned() else {
            self.header("");
            return self.note("This version of Makelar Code doesn't publish engine settings yet. Update it from the Plugins view.");
        };
        let label = text(&e["label"]);
        let acp = id.starts_with("acp:");

        self.header("Status");
        self.engine_row(&e["status"]);
        if acp && !flag(&e["ready"]) {
            let hint = text(&e["installHint"]);
            if !hint.is_empty() {
                let copy = self.local(Local::Copy(hint.clone()));
                let b = vec![self.button("Copy", copy)];
                self.with_buttons("Install", &hint, b);
            }
        }
        let enabled = self.cmd(Cmd::Plugin {
            action: "eng_cfg_enabled".into(),
            values: vec![("eng_cfg_enabled".into(), Src::ChosenBool), ("eng_id".into(), Src::Text(id.to_owned()))],
            leave: false,
            clear: Vec::new(),
            confirm: None,
        });
        self.toggle("Show in the engine menu", "Off leaves it out of “New Conversation With”.", flag(&e["enabled"]), true, enabled);
        self.footer(&text(&e["summary"]));

        match id {
            "antigravity" => return self.agy_behavior(&s["antigravity"]),
            "makelar" => return self.makelar(&s["makelar"]),
            _ => {}
        }
        for sec in e["pages"]["engine"].as_array().cloned().unwrap_or_default() {
            self.published_section(&sec, id);
        }
        if id == "api" {
            return;
        }

        // Fields start as the saved values (and follow them).
        let k = |f: &str| format!("eng.{id}.{f}");
        let published: Vec<(String, String)> = ["path", "args", "env", "home"].iter().map(|f| (k(f), text(&e[*f]))).collect();
        let seen = published.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join("\u{1}");
        let seen_key = k("_seen");
        if self.page.drafts.get(&seen_key) != Some(&seen) {
            for (key, val) in &published {
                self.page.drafts.insert(key.clone(), val.clone());
            }
            self.page.drafts.insert(seen_key, seen);
        }

        self.header("Launch");
        let binary = text(&e["binary"]);
        let custom = id == "custom";
        let mut values: Vec<(String, Src)> = vec![("eng_id".into(), Src::Text(id.to_owned())), ("eng_path".into(), Src::Draft(k("path")))];
        if id != "pi" {
            values.extend([("eng_args".into(), Src::Draft(k("args"))), ("eng_env".into(), Src::Draft(k("env")))]);
        }
        let home_var = text(&e["homeVar"]);
        if !home_var.is_empty() {
            values.push(("eng_home".into(), Src::Draft(k("home"))));
        }
        let save = self.cmd(Cmd::Plugin { action: "eng_cfg_save".into(), values, leave: false, clear: Vec::new(), confirm: None });
        let path_hint = match id {
            "custom" => "/path/to/your-agent or a wrapper script".to_owned(),
            "claude" => "The claude that comes with Makelar Code".to_owned(),
            _ => format!("Found on PATH ({binary})"),
        };
        self.field(if custom { "Command" } else { "Binary path" }, &k("path"), &path_hint, Some(save));
        if !home_var.is_empty() {
            let hint = match id {
                "claude" => "~/.claude · another folder for another account",
                "codex" => "~/.codex · another folder for another account",
                _ => "Another folder for another account",
            };
            self.field(&home_var, &k("home"), hint, Some(save));
        }
        if id != "pi" {
            let default_args = text(&e["defaultArgs"]);
            let args_hint = match (default_args.is_empty(), id) {
                (false, _) => format!("Added after {default_args}"),
                (true, "claude") => "e.g. --add-dir ../shared".to_owned(),
                _ => "e.g. --profile work".to_owned(),
            };
            self.field("Extra flags", &k("args"), &args_hint, Some(save));
            self.field("Environment", &k("env"), "NAME=value; OTHER=value", Some(save));
        }
        if custom {
            let pick = Cmd::Plugin {
                action: "eng_cfg_protocol".into(),
                values: vec![("eng_cfg_protocol".into(), Src::Chosen), ("eng_id".into(), Src::Text(id.to_owned()))],
                leave: false,
                clear: Vec::new(),
                confirm: None,
            };
            self.picker("Speaks", "", &options(&e["protocols"]), &text(&e["protocol"]), pick);
        }
        let b = vec![self.primary("Save", save)];
        self.with_buttons("", "", b);
        let key = if acp { format!("acp.{}", id.trim_start_matches("acp:")) } else { id.to_owned() };
        self.footer(&format!(
            "{label} uses these from its next conversation; a running one restarts before its next message. Empty fields use the defaults. Saved in your settings.json as makelarCode.{key}.path, .customFlags and .environmentVariables{}; a workspace's .korupsi/settings.json can override them.",
            if id == "codex" { ", .homePath" } else { "" }
        ));
    }

    /// Another engine's Model, Permissions, MCP, Account or Customize page,
    /// as its plugin publishes it (`engineConfigs[].pages`).
    fn engine_published(&mut self, cat: Cat, id: &str, s: &Value) {
        let e = s["engineConfigs"].as_array().and_then(|l| l.iter().find(|e| e["id"] == id)).cloned().unwrap_or(Value::Null);
        let mut sections = e["pages"][cat.page_key()].as_array().cloned().unwrap_or_default();
        // Antigravity's own screen, spread over the same pages; the plugin's
        // shared sections (rules, skills) follow.
        if id == "antigravity" {
            let v = &s["antigravity"];
            match cat {
                Cat::Account => return self.agy_account(v),
                Cat::Model => return self.agy_model(v),
                Cat::Permissions => {
                    self.agy_permissions(v);
                    sections.retain(|sec| sec["badge"] == "shared");
                }
                Cat::Skills => self.agy_skills(v),
                _ => {}
            }
            if !self.rows.is_empty() && sections.is_empty() {
                return;
            }
        }
        if sections.is_empty() {
            self.header("");
            return self.note("Nothing to set here for this engine.");
        }
        for sec in &sections {
            self.published_section(sec, id);
        }
    }

    /// One published section: its rows, as controls and lines.
    fn published_section(&mut self, sec: &Value, engine: &str) {
        let shared = sec["badge"] == "shared";
        self.header(&text(&sec["title"]));
        for r in sec["rows"].as_array().cloned().unwrap_or_default() {
            let title = text(&r["title"]);
            let detail = text(&r["detail"]);
            // What a control sends: its fixed values, then the new one.
            let cmd = |src: Src| {
                let mut values: Vec<(String, Src)> = r["send"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), Src::Text(v.as_str().unwrap_or_default().to_owned()))).collect()).unwrap_or_default();
                values.push((text(&r["valueKey"]), src));
                Cmd::Plugin { action: text(&r["action"]), values, leave: false, clear: Vec::new(), confirm: None }
            };
            match r["kind"].as_str().unwrap_or("item") {
                "picker" => self.picker(&title, &detail, &options(&r["options"]), &text(&r["value"]), cmd(Src::Chosen)),
                "toggle" => {
                    let c = self.cmd(cmd(Src::ChosenBool));
                    self.toggle(&title, &detail, flag(&r["on"]), true, c);
                }
                "field" => {
                    // Starts as the saved value, and follows it.
                    let key = format!("pg.{engine}.{}.{}", text(&r["action"]), text(&r["send"]["eng_key"]));
                    let saved = text(&r["value"]);
                    let seen = format!("{key}__seen");
                    if self.page.drafts.get(&seen) != Some(&saved) {
                        self.page.drafts.insert(key.clone(), saved.clone());
                        self.page.drafts.insert(seen, saved);
                    }
                    let c = self.cmd(cmd(Src::Draft(key.clone())));
                    self.field(&title, &key, &text(&r["placeholder"]), Some(c));
                    let save = self.button("Save", c);
                    if let Some(row) = self.rows.last_mut() {
                        row.detail = detail;
                        row.buttons = vec![save];
                    }
                }
                "na" => self.item(Row { title, detail, value: "Not offered".into(), status: Status::Quiet, ..Default::default() }),
                _ => {
                    let mut buttons = Vec::new();
                    for b in r["buttons"].as_array().cloned().unwrap_or_default() {
                        let c = if let Some(to) = b["goto"].as_object() {
                            let page = Cat::ALL.into_iter().find(|c| c.page_key() == to["page"].as_str().unwrap_or_default()).unwrap_or(Cat::Engine);
                            self.local(Local::Goto(to["engine"].as_str().unwrap_or("claude").to_owned(), page.id()))
                        } else if flag(&b["leave"]) {
                            self.leave(text(&b["action"]))
                        } else {
                            self.act(text(&b["action"]))
                        };
                        buttons.push(self.button(&text(&b["title"]), c));
                    }
                    let status = match r["status"].as_str() {
                        Some("ok") => Status::Ok,
                        Some("warn") => Status::Warn,
                        Some("quiet") => Status::Quiet,
                        _ => Status::None,
                    };
                    self.item(Row { title, detail, value: text(&r["value"]), status, mono: flag(&r["mono"]), buttons, ..Default::default() });
                }
            }
        }
        let footer = text(&sec["footer"]);
        self.footer(&if shared { format!("Shared with every engine. {footer}") } else { footer });
    }

    /// Settings ▸ General ▸ Text Generation: what
    /// writes titles, branch names, commit messages and PRs, and in which
    /// style. The fields start as the saved values (and follow them).
    fn text_generation(&mut self, tg: &Value) {
        let published = [("tg_model", "model"), ("tg_title", "titleStyle"), ("tg_commit", "commitStyle"), ("tg_pr", "prStyle"), ("tg_branch", "branchStyle")]
            .map(|(k, f)| (k, text(&tg[f])));
        let seen = published.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join("\u{1}");
        if self.page.drafts.get("tg__seen") != Some(&seen) {
            for (k, val) in &published {
                self.page.drafts.insert(k.to_string(), val.clone());
            }
            self.page.drafts.insert("tg__seen".into(), seen);
        }
        let testing = flag(&tg["testing"]);
        let test = self.act("textgen_test");
        let test_btn = Button { enabled: !testing, ..self.button(if testing { "Testing…" } else { "Test" }, test) };
        self.header_with("Text Generation", vec![test_btn]);
        let provider = chosen_cmd("textgen_provider");
        self.picker("Written by", "", &options(&tg["providers"]), &text(&tg["provider"]), provider);
        let save = self.submit(
            "textgen_save",
            &[("tg_model", "tg_model"), ("tg_title", "tg_title"), ("tg_commit", "tg_commit"), ("tg_pr", "tg_pr"), ("tg_branch", "tg_branch")],
            &[],
            false,
        );
        let default_model = text(&tg["defaultModel"]);
        let model_hint = if default_model.is_empty() { "The connection's model".to_owned() } else { format!("Default: {default_model}") };
        self.field("Model", "tg_model", &model_hint, Some(save));
        self.field("Chat titles", "tg_title", "Style, e.g. in Indonesian, start with a verb", Some(save));
        self.field("Branch names", "tg_branch", "Style, e.g. start with feat- or fix-", Some(save));
        self.field("Commit messages", "tg_commit", "Style, e.g. Conventional Commits, no body", Some(save));
        self.field("Pull requests", "tg_pr", "Style, e.g. add a Testing section", Some(save));
        let save_btn = vec![self.primary("Save", save)];
        self.with_buttons("", "", save_btn);
        let titles = self.cmd(chosen_bool("toggle_textgen_titles"));
        self.toggle(
            "Title chats automatically",
            "After the first turn, on engines that don't title their chats themselves (Claude Code does). Any chat: Regenerate Title in its menu.",
            flag(&tg["autoTitles"]),
            true,
            titles,
        );
        self.outcome(&tg["test"]);
        self.footer("A small, cheap model writes these short texts, apart from the chat's engine. Makelar's API connection reaches OpenAI, Anthropic, OpenRouter and others (Settings ▸ Makelar). A worktree chat made without a name is named from its first message.");
    }

    /// Settings ▸ General ▸ Voice: who turns the
    /// microphone into text, and how.
    fn voice(&mut self, v: &Value) {
        let published = [("vc_language", "language"), ("vc_dictionary", "dictionary"), ("vc_cloud_url", "cloudUrl"), ("vc_cloud_model", "cloudModel")].map(|(k, f)| (k, text(&v[f])));
        let seen = published.iter().map(|(_, x)| x.as_str()).collect::<Vec<_>>().join("\u{1}");
        if self.page.drafts.get("vc__seen") != Some(&seen) {
            for (k, val) in &published {
                self.page.drafts.insert(k.to_string(), val.clone());
            }
            self.page.drafts.insert("vc__seen".into(), seen);
        }
        self.header("Voice");
        let engine = text(&v["engine"]);
        let pick = chosen_cmd("voice_engine");
        self.picker("Microphone types with", "", &options(&v["engines"]), &engine, pick);
        if engine == "system" {
            return self.footer("The system's own dictation types into the message box (its language and shortcut are the system's). Pick another engine for a dictionary, translation and tidying.");
        }
        let save = self.submit(
            "voice_save",
            &[("vc_language", "vc_language"), ("vc_dictionary", "vc_dictionary"), ("vc_cloud_url", "vc_cloud_url"), ("vc_cloud_model", "vc_cloud_model"), ("vc_key", "vc_key")],
            &["vc_key"],
            false,
        );
        if engine == "local" {
            let model = chosen_cmd("voice_model");
            self.picker("Model", "", &options(&v["models"]), &text(&v["model"]), model);
            match v["whisper"].as_str() {
                Some(path) => self.info("whisper.cpp", path),
                None => self.item(Row {
                    title: "whisper.cpp isn't installed".into(),
                    detail: "macOS: brew install whisper-cpp. Linux and Windows: build or download whisper-cli from github.com/ggerganov/whisper.cpp and put it on PATH.".into(),
                    status: Status::Warn,
                    ..Default::default()
                }),
            }
            let busy = v["busy"].as_str().map(str::to_owned);
            if let Some(busy) = &busy {
                self.item(Row { title: busy.clone(), control: Control::Busy, ..Default::default() });
            } else if !flag(&v["modelReady"]) {
                let dl = self.act("voice_download");
                let b = vec![self.button("Download", dl)];
                self.with_buttons("The model isn't downloaded yet", "Downloaded once to ~/.korupsi/models (else on first use).", b);
            }
        } else {
            self.field("Service URL", "vc_cloud_url", "https://api.openai.com/v1 (or Groq: https://api.groq.com/openai/v1)", Some(save));
            self.field("Model", "vc_cloud_model", "whisper-1, gpt-4o-transcribe, whisper-large-v3", Some(save));
            let prompt = if flag(&v["cloudKey"]) { "Saved in the keychain · paste to replace" } else { "Not set" };
            self.field("API Key", "vc_key", prompt, Some(save));
            if let Some(r) = self.rows.last_mut() {
                r.control = Control::Secure;
            }
            if flag(&v["cloudKey"]) {
                let forget = self.act("voice_key_forget");
                let b = vec![self.button("Remove Key", forget)];
                self.with_buttons("", "", b);
            }
        }
        self.field("Language", "vc_language", "auto, or a code: en, id, ja…", Some(save));
        self.field("Dictionary", "vc_dictionary", "Words to spell right, comma-separated: Korupsi, Slint", Some(save));
        let save_btn = vec![self.primary("Save", save)];
        self.with_buttons("", "", save_btn);
        let translate = self.cmd(chosen_bool("toggle_voice_translate"));
        self.toggle("Translate into English", "Whatever language you speak, the text comes out in English.", flag(&v["translate"]), true, translate);
        let cleanup = self.cmd(chosen_bool("toggle_voice_cleanup"));
        self.toggle("Tidy with the text generator", "Removes filler words and false starts and fixes punctuation (one short call to the model in Text Generation above).", flag(&v["cleanup"]), true, cleanup);
        self.outcome(&v["outcome"]);
        self.footer("Tap the microphone to start and again to stop, or hold it while you talk. Recording needs ffmpeg (macOS: brew install ffmpeg). A project's .korupsi/dictionary.txt (one word per line) adds to the dictionary.");
    }

    // ── Customize ────────────────────────────────────────────────────────

    fn customize(&mut self, cat: Cat, s: &Value, customize: Option<&Value>) {
        let Some(c) = customize.filter(|c| !c.is_null()) else {
            if customize.is_some() {
                return self.elsewhere(&text(&s["engineLabel"]));
            }
            self.header("");
            return self.reading("Claude Code's customizations");
        };
        let in_chat = c["inChat"].as_bool().unwrap_or_else(|| s["engine"].as_str().is_none_or(|e| e == "claude"));
        if !in_chat {
            self.elsewhere(&text(&s["engineLabel"]));
        }
        // Reading, how the last change went, and Refresh.
        let loading = flag(&c["loading"]);
        self.header("");
        let r = self.act("customize_refresh");
        let refresh = vec![Button { enabled: !loading, ..self.button("Refresh", r) }];
        if loading {
            self.item(Row { title: "Reading…".into(), control: Control::Busy, buttons: refresh, ..Default::default() });
        } else if c["message"].is_object() {
            let error = flag(&c["message"]["error"]);
            self.item(Row { title: text(&c["message"]["text"]), status: if error { Status::Error } else { Status::Ok }, buttons: refresh, ..Default::default() });
        } else {
            self.item(Row { detail: "Changes apply to new messages.".into(), buttons: refresh, ..Default::default() });
        }
        match cat {
            Cat::Plugins => self.cc_plugins(c),
            Cat::Skills => self.skills(c, in_chat),
            Cat::Hooks => self.hooks(c, in_chat),
            Cat::Memory => self.memory(&c["memory"], in_chat),
            Cat::Agents => self.agents(&c["agents"], in_chat),
            _ => self.styles(&c["styles"], in_chat),
        }
    }

    fn cc_plugins(&mut self, c: &Value) {
        let plugins = &c["plugins"];
        if plugins.is_null() {
            self.header("");
            if flag(&c["pluginsLoading"]) {
                self.reading("plugins");
            } else {
                self.note("Claude Code lists plugins once it's found.");
            }
            return;
        }
        self.header("Installed");
        let installed = plugins["installed"].as_array().cloned().unwrap_or_default();
        if installed.is_empty() {
            self.note("No plugins installed.");
        }
        for p in &installed {
            let (n, id) = (int(&p["n"]), text(&p["id"]));
            let toggle = self.act(format!("plugin_act:{{v}}:{n}"));
            CHOICES.with(|m| m.borrow_mut().insert(toggle, vec!["disable".into(), "enable".into()]));
            let update = self.act(format!("plugin_act:update:{n}"));
            let rm = self.confirmed(format!("plugin_act:uninstall:{n}"), format!("Uninstall “{id}”?"), "Its skills, agents, hooks and MCP servers go with it.", "Uninstall", true);
            let menu = vec![self.button("Update", update), Button { destructive: true, ..self.button("Uninstall…", rm) }];
            let version = Some(text(&p["version"])).filter(|v| !v.is_empty()).unwrap_or_else(|| "?".into());
            self.item(Row {
                title: id,
                detail: format!("{version} · {}", text(&p["scope"])),
                control: Control::Toggle,
                on: flag(&p["enabled"]),
                cmd: toggle,
                menu,
                ..Default::default()
            });
        }

        let busy = flag(&c["pluginsLoading"]);
        let available = int(&plugins["available"]);
        self.header("Browse");
        self.page.drafts.entry("plugin_query".into()).or_insert_with(|| text(&c["pluginQuery"]));
        let search = self.submit("plugin_query", &[("plugin_query", "plugin_query")], &[], false);
        let prompt = if available == 1 { "Search 1 plugin (Enter)".to_owned() } else { format!("Search {available} plugins (Enter)") };
        self.field("Search", "plugin_query", &prompt, Some(search));
        self.draft_picker("Install for", "plugin_scope", &options(&c["pluginScopes"]), "user");
        self.page.drafts.entry("plugin_scope".into()).or_insert_with(|| "user".into());
        let found = plugins["found"].as_array().cloned().unwrap_or_default();
        if found.is_empty() {
            self.note(if available == 0 { "Add a marketplace to find plugins." } else { "No plugins match." });
        }
        for p in &found {
            let install = self.cmd(Cmd::Plugin {
                action: format!("plugin_install:{}", text(&p["id"])),
                values: vec![("plugin_scope".into(), Src::Draft("plugin_scope".into()))],
                leave: false,
                clear: Vec::new(),
                confirm: None,
            });
            let b = vec![Button { enabled: !busy, ..self.button("Install", install) }];
            self.item(Row { title: format!("{}   {}", text(&p["name"]), text(&p["marketplace"])), detail: text(&p["description"]), buttons: b, ..Default::default() });
        }

        let up = self.act("market_update");
        let up = self.button("Update All", up);
        self.header_with("Marketplaces", vec![up]);
        for m in plugins["marketplaces"].as_array().cloned().unwrap_or_default() {
            let name = text(&m["name"]);
            let rm = self.confirmed(format!("market_remove:{name}"), format!("Remove the “{name}” marketplace?"), "Plugins installed from it stay installed.", "Remove", true);
            let b = vec![self.button("Remove…", rm)];
            self.with_buttons(&name, &text(&m["source"]), b);
        }
        let add = self.submit("market_add", &[("market_source", "market_source")], &["market_source"], false);
        self.field("Add", "market_source", "owner/repo, a URL or a folder", Some(add));
        let b = vec![Button { enabled: self.filled("market_source"), ..self.button("Add", add) }];
        self.with_buttons("", "", b);
    }

    fn skills(&mut self, c: &Value, in_chat: bool) {
        let Some(skills) = c["skills"].as_array() else {
            self.header("");
            if !in_chat {
                return self.note("Start a Claude Code chat to view and edit Claude Code's skills.");
            }
            return self.reading("skills");
        };
        let states: Vec<(String, String)> = c["skillStates"].as_array().into_iter().flatten().map(|s| (text(&s[0]), text(&s[1]))).collect();
        self.header("");
        self.field("Filter", "skill_filter", &format!("Filter {} skills", skills.len()), None);
        let words = self.page.draft("skill_filter").trim().to_lowercase();
        let shown: Vec<&Value> = skills
            .iter()
            .filter(|k| words.is_empty() || text(&k["name"]).to_lowercase().contains(&words) || text(&k["description"]).to_lowercase().contains(&words))
            .collect();
        if shown.is_empty() {
            self.note("No skills match.");
        }
        for k in shown {
            let name = text(&k["name"]);
            let tokens = int(&k["tokens"]);
            let title = format!(
                "{}   {}{}",
                k["title"].as_str().unwrap_or(&name),
                text(&k["source"]),
                if tokens > 0 { format!(" · {tokens} tokens") } else { String::new() }
            );
            let state = text(&k["state"]);
            if let Some(locked) = k["locked"].as_str() {
                let label = states.iter().find(|(v, _)| *v == state).map_or(state.clone(), |(_, l)| l.clone());
                self.item(Row { title, detail: format!("{}\n{locked}", text(&k["description"])), value: format!("{label} · locked"), ..Default::default() });
            } else {
                let cmd = plain(format!("skill_state:{{v}}:{name}"));
                self.picker(&title, &text(&k["description"]), &states, &state, cmd);
            }
        }
    }

    fn hooks(&mut self, c: &Value, in_chat: bool) {
        let hooks = &c["hooks"];
        if hooks.is_null() {
            self.header("");
            if !in_chat {
                return self.note("Start a Claude Code chat to view and edit Claude Code's hooks.");
            }
            return self.reading("hooks");
        }
        let list = hooks["hooks"].as_array().cloned().unwrap_or_default();
        if let Some(locked) = hooks["locked"].as_str() {
            self.header("");
            self.item(Row { title: locked.into(), status: Status::Warn, ..Default::default() });
        }
        if list.is_empty() {
            self.header("Hooks");
            self.note("No hooks yet.");
        }
        let mut events: Vec<String> = list.iter().map(|h| text(&h["event"])).collect();
        events.sort();
        events.dedup();
        for event in events {
            self.header(&event);
            for h in list.iter().filter(|h| h["event"] == event.as_str()) {
                let mut b = Vec::new();
                if flag(&h["removable"]) {
                    let rm = self.act(format!("hook_remove:{}", int(&h["n"])));
                    b.push(self.button("Remove", rm));
                }
                let matcher = text(&h["matcher"]);
                self.item(Row {
                    title: if matcher.is_empty() { "Every time".into() } else { matcher },
                    detail: format!("{}\n{}", text(&h["command"]), text(&h["source"])),
                    mono: true,
                    buttons: b,
                    ..Default::default()
                });
            }
        }
        let evs = hooks["events"].as_array().cloned().unwrap_or_default();
        if hooks["locked"].is_null() && !evs.is_empty() {
            self.header("Add Hook");
            let first = text(&evs[0]["name"]);
            let chosen = self.page.draft_or("hook_event", &first);
            self.page.drafts.insert("hook_event".into(), chosen.clone());
            let picked = evs.iter().find(|e| e["name"] == chosen.as_str()).cloned().unwrap_or(Value::Null);
            let names: Vec<(String, String)> = evs.iter().map(|e| (text(&e["name"]), text(&e["name"]))).collect();
            self.picker("When", &text(&picked["summary"]), &names, &chosen, Cmd::Local(Local::Draft("hook_event".into())));
            if flag(&picked["matcher"]) {
                self.field("Matcher", "hook_matcher", "Edit|Write (empty: all)", None);
            }
            let add = self.submit(
                "hook_add",
                &[("hook_event", "hook_event"), ("hook_matcher", "hook_matcher"), ("hook_command", "hook_command"), ("hook_source", "hook_source")],
                &["hook_matcher", "hook_command"],
                false,
            );
            self.field("Command", "hook_command", "cargo fmt", Some(add));
            self.draft_picker("Save in", "hook_source", &options(&c["hookSources"]), "localSettings");
            self.page.drafts.entry("hook_source".into()).or_insert_with(|| "localSettings".into());
            let b = vec![Button { enabled: self.filled("hook_command"), ..self.primary("Add Hook", add) }];
            self.with_buttons("", "", b);
        }
    }

    fn memory(&mut self, v: &Value, in_chat: bool) {
        if v.is_null() {
            self.header("");
            if !in_chat {
                return self.note("Start a Claude Code chat to view and edit Claude Code's memory.");
            }
            return self.reading("memory");
        }
        if v["auto"].is_object() {
            self.header("");
            let c = self.act("memory_auto");
            self.toggle("Auto memory", "Claude saves notes it wants to remember.", flag(&v["auto"]["on"]), flag(&v["auto"]["switchable"]), c);
        }
        // "Draft for Me": the agent writes the instructions.
        let draft = self.leave("memory_draft");
        let draft = self.button("Draft for Me", draft);
        self.header_with("Project Instructions", vec![draft]);
        self.footer("The agent reads the repository and drafts CLAUDE.md (AGENTS.md on other engines), or suggests improvements to the one there.");
        for (title, key) in [("Instructions (CLAUDE.md)", "files"), ("Saved Memories", "memories"), ("Folders", "folders")] {
            let list = v[key].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                continue;
            }
            self.header(title);
            for file in list {
                let exists = flag(&file["exists"]);
                let path = text(&file["path"]);
                let open = self.leave(format!("memory_open:{}", text(&file["id"])));
                let b = vec![self.button(if exists { "Open" } else { "Create and Open" }, open)];
                let copy = self.local(Local::Copy(path.clone()));
                let mut menu = vec![self.button("Copy Path", copy)];
                if exists {
                    let r = self.local(Local::Reveal(path.clone()));
                    menu.push(self.button(reveal_label(), r));
                }
                self.item(Row { title: text(&file["label"]), detail: text(&file["detail"]), buttons: b, menu, ..Default::default() });
            }
        }
    }

    /// New Agent and New Style: a name, what it's for, where it's saved.
    fn new_file(&mut self, title: &str, name_prompt: &str, what: &str, what_prompt: &str, action: &str, prefix: &str) {
        self.header(title);
        let (name, desc, scope) = (format!("{prefix}_name"), format!("{prefix}_description"), format!("{prefix}_scope"));
        self.field("Name", &name, name_prompt, None);
        self.field(what, &desc, what_prompt, None);
        let scopes = [("project", "This project"), ("user", "All projects")].map(|(v, l)| (v.to_owned(), l.to_owned()));
        self.draft_picker("Save in", &scope, &scopes, "project");
        self.page.drafts.entry(scope.clone()).or_insert_with(|| "project".into());
        let create = self.submit(action, &[(&name, &name), (&desc, &desc), (&scope, &scope)], &[&name, &desc], true);
        let b = vec![Button { enabled: self.filled(&name), ..self.primary("Create and Open", create) }];
        self.with_buttons("", "", b);
    }

    fn agents(&mut self, v: &Value, in_chat: bool) {
        let Some(agents) = v.as_array() else {
            self.header("");
            if !in_chat {
                return self.note("Start a Claude Code chat to view and edit Claude Code's agents.");
            }
            return self.reading("agents");
        };
        self.header("Agents");
        for a in agents.clone() {
            if flag(&a["custom"]) {
                let open = self.leave(format!("agent_open:{}", int(&a["n"])));
                let b = vec![self.button("Open", open)];
                self.with_buttons(&text(&a["name"]), &text(&a["description"]), b);
            } else {
                self.item(Row { title: text(&a["name"]), detail: text(&a["description"]), value: "Built in".into(), ..Default::default() });
            }
        }
        self.new_file("New Agent", "code-reviewer", "Use it for", "Reviews diffs for bugs before a commit", "agent_add", "agent");
    }

    fn styles(&mut self, v: &Value, in_chat: bool) {
        if v.is_null() {
            self.header("");
            if !in_chat {
                return self.note("Start a Claude Code chat to view and edit Claude Code's output styles.");
            }
            return self.reading("output styles");
        }
        self.header("Style");
        let styles: Vec<(String, String)> = v["available"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(|s| (s.to_owned(), s.to_owned())).collect();
        let c = plain("style:{v}");
        self.picker("Output style", "", &styles, &text(&v["current"]), c);
        self.new_file("New Style", "Terse", "What it's for", "Short answers, no preamble", "style_add", "style");
    }
}

/// "Reveal in Finder" and its Windows and Linux names.
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(windows) {
        "Reveal in File Explorer"
    } else {
        "Open Containing Folder"
    }
}

crate::window::window_local! {
    /// The option values of each picker (and toggle) command, by its index:
    /// the UI sends the index (`true`/`false` for a toggle).
    static CHOICES: std::cell::RefCell<HashMap<usize, Vec<String>>> = std::cell::RefCell::new(HashMap::new());
}

/// What the UI's `value` for command `cmd` stands for: a picked index to
/// its option's value; a toggle's `true`/`false` to its pair, when it has
/// one ("on"/"off", "enable"/"disable").
pub fn chosen(cmd: usize, value: &str) -> String {
    CHOICES.with(|c| {
        let c = c.borrow();
        let Some(list) = c.get(&cmd) else { return value.to_owned() };
        let index = match value {
            "true" => Some(1),
            "false" => Some(0),
            v => v.parse::<usize>().ok(),
        };
        index.and_then(|i| list.get(i).cloned()).unwrap_or_else(|| value.to_owned())
    })
}

/// Forgets the last build's picker options (before a new one).
pub fn clear_choices() {
    CHOICES.with(|c| c.borrow_mut().clear());
}

fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_search_finds_a_row_and_lights_it() {
        // "trailing whitespace" is in no category's name or keywords:
        // General's editor row has it.
        let mut p = Page { query: "trailing whitespace".into(), ..Page::default() };
        let app = AppInfo::default();
        assert!(!Cat::General.matches(&p.query));
        let cats = p.categories_with(&app, None, None);
        assert!(cats.contains(&Cat::General), "{cats:?}");
        p.cat = Some(Cat::General);
        let rows = p.build(&app, None, None);
        let lit: Vec<&Row> = rows.iter().filter(|r| r.highlight).collect();
        assert_eq!(lit.len(), 1);
        assert!(lit[0].first_match && lit[0].title.to_lowercase().contains("trailing whitespace"));
        p.query.clear();
        assert!(p.build(&app, None, None).iter().all(|r| !r.highlight && !r.first_match));
    }

    #[test]
    fn the_palette_lists_rows_and_only_plugin_ones_once_published() {
        let app = AppInfo::default();
        let local = palette_rows(&app, None);
        assert!(local.iter().any(|(c, t)| *c == Cat::General && t.to_lowercase().contains("word wrap")), "{local:?}");
        assert!(local.iter().all(|(c, _)| !c.needs_plugin()));
        let all = palette_rows(&agent_app(), Some(&sample()));
        assert!(all.iter().any(|(c, _)| *c == Cat::Permissions), "{all:?}");
        assert!(all.iter().all(|(c, _)| !c.is_customize()));
    }

    fn agent_app() -> AppInfo {
        AppInfo { agent_installed: true, agent_running: true, ..Default::default() }
    }

    fn sample() -> Value {
        json!({
            "engine": "claude", "engineLabel": "Claude Code", "message": null,
            "general": { "default": "claude", "engineOptions": [["claude", "Claude Code"]], "engines": [{"label": "Claude Code", "ready": true, "asks": true, "detail": "Signed in"}], "contextTipAt": "80", "contextTips": [["80", "80%"]], "files": null },
            "model": { "model": "opus", "models": [["opus", "Opus"], ["sonnet", "Sonnet"]], "effort": "high", "efforts": [["default","Default"],["high","High"]], "fast": {"on": false, "unavailable": null}, "graph": {"available": true, "workspace": true, "building": false, "status": null} },
            "permissions": { "mode": "default", "initial": "plan", "modes": [{"id":"default","label":"Ask","detail":"Asks"},{"id":"plan","label":"Plan","detail":"Plans"}], "allowBypass": false, "rules": [{"n":0,"rule":"Bash(ls)","behavior":"allow","description":"","source":"Local","editable":true}], "rulesLoading": false, "rulesMessage": null, "behaviors": [["allow","Allow"],["deny","Deny"]], "destinations": [["localSettings","Local"]], "sandbox": null, "unavailable": null },
            "mcp": { "live": true, "loading": false, "message": null, "transport": "", "servers": [{"name":"sentry","scope":"user","transport":"http","target":"https://x","status":"needs-auth","tools":0,"error":null,"remote":true,"removable":true}], "unavailable": null },
            "account": { "signedIn": false, "offers": {"login": true} , "plan": {}, "remote": {}, "chrome": null, "design": {} },
            "antigravity": { "status": {"label":"Antigravity","ready":false,"asks":true}, "inChat": false, "models": [], "windows": [] },
            "makelar": null,
        })
    }

    fn page(cat: Cat) -> Page {
        Page { open: true, cat: Some(cat), ..Default::default() }
    }

    fn engine_configs() -> Value {
        let row = |id: &str, label: &str, ready: bool| json!({
            "id": id, "label": label, "summary": "S.", "ready": ready, "status": {"label": label, "ready": ready, "asks": true, "detail": ""},
            "enabled": true, "path": null, "binary": "x", "args": "--a", "env": "A=1", "home": null, "homeVar": if id == "codex" { json!("CODEX_HOME") } else { Value::Null }, "protocol": "plain",
            "protocols": [["plain", "Plain"]], "defaultArgs": null, "installHint": "npm i -g x",
            "pages": {
                "engine": [],
                "model": [{ "title": "Model", "badge": "", "footer": "F.", "rows": [
                    { "kind": "picker", "title": "Reasoning effort", "detail": "", "action": "eng_opt", "send": { "eng_id": id, "eng_key": "reasoningEffort" }, "valueKey": "eng_value", "value": "", "options": [["", "Default"], ["high", "High"]] },
                    { "kind": "field", "title": "Spend limit", "detail": "", "action": "eng_opt", "send": { "eng_id": id, "eng_key": "maxCredits" }, "valueKey": "eng_value", "value": "5", "placeholder": "No limit" },
                    { "kind": "na", "title": "Effort", "detail": "Can't." }
                ]}],
                "mcp": [{ "title": "Servers", "badge": "shared", "footer": "One list.", "rows": [
                    { "kind": "item", "title": "", "detail": "", "status": "", "buttons": [{ "title": "Add or Edit Servers…", "goto": { "engine": "claude", "page": "mcp" } }] }
                ]}],
            },
        });
        json!([row("claude", "Claude Code", true), row("codex", "Codex", true), row("acp:gemini", "Gemini CLI", false), row("acp:copilot", "GitHub Copilot CLI", true)])
    }

    #[test]
    fn every_engine_gets_claude_codes_pages() {
        let mut s = sample();
        s["engineConfigs"] = engine_configs();
        let choices = engine_choices(Some(&s));
        assert_eq!(choices[2], ("acp:gemini".to_string(), "Gemini CLI — Not Installed".to_string()));

        // The Engine page: how it starts, saved for that engine.
        let mut p = Page { engine: "codex".into(), ..page(Cat::Engine) };
        clear_choices();
        let rows = p.build(&agent_app(), Some(&s), None);
        let flags = rows.iter().find(|r| r.title == "Extra flags").unwrap();
        assert_eq!(flags.value, "--a", "fields start as the saved values");
        assert!(rows.iter().any(|r| r.title == "CODEX_HOME"));
        let (action, sent) = p.resolve(&p.cmds[flags.cmd], "").unwrap();
        assert_eq!(action, "eng_cfg_save");
        assert!(sent.contains(&("eng_id".to_string(), json!("codex"))) && sent.contains(&("eng_env".to_string(), json!("A=1"))));

        // Its Model page: what the plugin publishes, saved through eng_opt.
        let mut p = Page { engine: "codex".into(), ..page(Cat::Model) };
        let rows = p.build(&agent_app(), Some(&s), None);
        let effort = rows.iter().find(|r| r.title == "Reasoning effort").unwrap();
        let (action, sent) = p.resolve(&p.cmds[effort.cmd], &chosen(effort.cmd, "1")).unwrap();
        assert_eq!(action, "eng_opt");
        assert!(sent.contains(&("eng_key".to_string(), json!("reasoningEffort"))) && sent.contains(&("eng_value".to_string(), json!("high"))));
        let limit = rows.iter().find(|r| r.title == "Spend limit").unwrap();
        assert_eq!(limit.value, "5");
        assert!(rows.iter().any(|r| r.title == "Effort" && r.value == "Not offered"));

        // A link to where a shared setting lives.
        let mut p = Page { engine: "codex".into(), ..page(Cat::Mcp) };
        let rows = p.build(&agent_app(), Some(&s), None);
        let link = rows.iter().find(|r| r.buttons.iter().any(|b| b.label.starts_with("Add or Edit"))).unwrap();
        assert_eq!(p.cmds[link.buttons[0].cmd], Cmd::Local(Local::Goto("claude".into(), Cat::Mcp.id())));
        assert!(rows.iter().any(|r| r.kind == Kind::Footer && r.title.starts_with("Shared with every engine")));

        // Claude Code keeps its own pages.
        let mut p = Page { engine: "claude".into(), ..page(Cat::Model) };
        let rows = p.build(&agent_app(), Some(&s), None);
        assert!(rows.iter().any(|r| r.title == "Model" && r.control == Control::Picker));
    }

    #[test]
    fn antigravity_account_lives_on_account_and_plan() {
        let mut s = sample();
        s["engineConfigs"] = json!([{ "id": "antigravity", "label": "Antigravity", "ready": true, "enabled": true, "summary": "S.", "status": { "label": "Antigravity", "ready": true, "asks": true }, "pages": {} }]);
        s["antigravity"] = json!({ "signedIn": true, "installed": true, "account": "me@gmail.com", "version": "agy 1.5.30", "apiKey": false, "models": [], "windows": [], "settings": { "gcp": "", "roles": [] } });
        let mut p = Page { engine: "antigravity".into(), ..page(Cat::Account) };
        let rows = p.build(&agent_app(), Some(&s), None);
        let account = rows.iter().find(|r| r.title == "Account").unwrap();
        assert_eq!((account.value.as_str(), account.detail.as_str()), ("me@gmail.com", "agy 1.5.30"), "no doubled agy");
        assert!(rows.iter().any(|r| r.title == "Gemini API Key" && r.kind == Kind::Header));
        let mut p = Page { engine: "antigravity".into(), ..page(Cat::Engine) };
        let rows = p.build(&agent_app(), Some(&s), None);
        assert!(!rows.iter().any(|r| r.title == "Google Account" || r.title == "Gemini API Key"));
    }

    #[test]
    fn search_finds_categories_by_keyword() {
        let p = Page { query: "sandbox".into(), ..Default::default() };
        assert_eq!(p.categories(), vec![Cat::Permissions]);
        let p = Page { query: "engine".into(), ..Default::default() };
        assert!(p.categories().contains(&Cat::Mcp) && !p.categories().contains(&Cat::Appearance));
        let p = Page { query: "copilot".into(), ..Default::default() };
        assert_eq!(p.categories(), vec![Cat::Engine]);
    }

    #[test]
    fn a_schedule_picks_its_own_engine_and_model() {
        let mut v = sample();
        v["general"]["schedules"] = json!([{"id": "s1", "name": "Audit", "cron": "0 9 * * *", "engine": "codex", "model": "gpt-5-codex", "enabled": true, "runs": 0, "lastStatus": ""}]);
        v["general"]["scheduleEngine"] = json!("antigravity");
        v["general"]["scheduleEngines"] = json!([
            {"id": "antigravity", "label": "Antigravity", "model": "gemini-4-neon", "models": [["gemini-4-neon", "Neon"], ["gemini-4-argon", "Argon"]]},
            {"id": "codex", "label": "Codex", "model": "default", "models": [["default", "Default"], ["gpt-5-codex", "GPT-5 Codex"]]},
            {"id": "api", "label": "API Model", "model": "", "models": []},
        ]);
        let mut p = page(Cat::General);
        clear_choices();
        let rows = p.build(&agent_app(), Some(&v), None);
        assert!(rows.iter().any(|r| r.title == "Audit" && r.detail.contains("codex (gpt-5-codex)")), "the list says what it runs on");
        let engine = rows.iter().find(|r| r.title == "Engine" && r.control == Control::Picker).unwrap();
        assert_eq!(engine.options, vec!["Antigravity", "Codex", "API Model"]);
        assert_eq!(engine.selected, 0, "the picker's engine to start");
        let model = rows.iter().find(|r| r.title == "Model" && r.control == Control::Picker).unwrap();
        assert_eq!((model.options.clone(), model.selected), (vec!["Neon".to_string(), "Argon".to_string()], 0));

        // Another engine: its models, and a model from the last one doesn't stick.
        p.drafts.insert("sched_engine".into(), "codex".into());
        p.drafts.insert("sched_model".into(), "gemini-4-argon".into());
        let rows = p.build(&agent_app(), Some(&v), None);
        let model = rows.iter().find(|r| r.title == "Model" && r.control == Control::Picker).unwrap();
        assert_eq!((model.options.clone(), model.selected), (vec!["Default".to_string(), "GPT-5 Codex".to_string()], 0));
        p.drafts.insert("sched_engine".into(), "api".into());
        let rows = p.build(&agent_app(), Some(&v), None);
        assert!(!rows.iter().any(|r| r.title == "Model" && r.control == Control::Picker));
        assert!(rows.iter().any(|r| r.title.contains("API Model's own settings") || r.detail.contains("API Model's own settings")));
    }

    #[test]
    fn pickers_send_the_option_value() {
        let mut p = page(Cat::Model);
        clear_choices();
        let rows = p.build(&agent_app(), Some(&sample()), None);
        let model = rows.iter().find(|r| r.title == "Model" && r.control == Control::Picker).unwrap();
        assert_eq!(model.options, vec!["Opus", "Sonnet"]);
        assert_eq!(model.selected, 0);
        let v = chosen(model.cmd, "1");
        assert_eq!(p.resolve(&p.cmds[model.cmd], &v).unwrap().0, "model:sonnet");
    }

    #[test]
    fn forms_send_drafts_and_stay_disabled_until_filled() {
        let mut p = page(Cat::Permissions);
        clear_choices();
        let rows = p.build(&agent_app(), Some(&sample()), None);
        let add = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Add Rule").unwrap();
        assert!(!add.enabled);
        p.drafts.insert("rule_text".into(), "Bash(npm test:*)".into());
        let rows = p.build(&agent_app(), Some(&sample()), None);
        let add = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Add Rule").unwrap().clone();
        assert!(add.enabled);
        let (action, values) = p.resolve(&p.cmds[add.cmd], "").unwrap();
        assert_eq!(action, "rule_add");
        assert!(values.contains(&("rule_behavior".into(), json!("allow"))), "defaults go out unpicked");
        assert!(values.contains(&("rule_text".into(), json!("Bash(npm test:*)"))));
        let bypass = rows.iter().find(|r| r.title == "Offer Bypass Permissions").unwrap();
        assert_eq!(p.resolve(&p.cmds[bypass.cmd], &chosen(bypass.cmd, "true")).unwrap().0, "allow_bypass:on");
    }

    #[test]
    fn servers_and_account_need_attention() {
        let s = sample();
        assert!(needs_attention(Cat::Mcp, Some(&s), "claude"));
        assert!(needs_attention(Cat::Account, Some(&s), "claude"));
        assert!(!needs_attention(Cat::Model, Some(&s), "claude"));
        let mut p = page(Cat::Mcp);
        let rows = p.build(&agent_app(), Some(&s), None);
        let sentry = rows.iter().find(|r| r.title.starts_with("sentry")).unwrap();
        assert_eq!(sentry.status, Status::Warn);
        assert!(sentry.buttons.iter().any(|b| b.label == "Sign In"));
        let remove = sentry.menu.iter().find(|b| b.label == "Remove…").unwrap();
        assert!(matches!(&p.cmds[remove.cmd], Cmd::Plugin { confirm: Some(_), action, .. } if action == "remove_mcp:user:sentry"));
    }

    #[test]
    fn without_the_agent_its_panes_say_why() {
        let mut p = page(Cat::Model);
        let rows = p.build(&AppInfo { agent_installed: true, ..Default::default() }, None, None);
        let start = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Start").unwrap();
        assert_eq!(p.cmds[start.cmd], Cmd::Local(Local::StartPlugin));
        // The app's own panes don't need it.
        let mut p = page(Cat::General);
        let rows = p.build(&AppInfo::default(), None, None);
        assert!(rows.iter().any(|r| r.title == "Frame monitor"));
    }

    #[test]
    fn claude_panes_on_another_engine_show_settings_below_banner() {
        let mut s = sample();
        s["engine"] = json!("antigravity");
        s["engineLabel"] = json!("Antigravity");
        s["permissions"]["inChat"] = json!(false);
        // Claude Code picked in the sidebar while the chat runs on Antigravity.
        let mut p = Page { engine: "claude".into(), ..page(Cat::Model) };
        let rows = p.build(&agent_app(), Some(&s), None);
        assert!(rows.iter().any(|r| r.title == "This chat runs on Antigravity"));
        assert!(rows.iter().any(|r| r.title == "Model" && r.control == Control::Picker));

        let mut p = Page { engine: "claude".into(), ..page(Cat::Permissions) };
        let rows = p.build(&agent_app(), Some(&s), None);
        assert!(rows.iter().any(|r| r.title == "This chat runs on Antigravity"));
        assert!(!rows.iter().any(|r| r.title == "This chat"));
        assert!(rows.iter().any(|r| r.title == "New chats start in"));
    }

    #[test]
    fn cleared_settings_and_customize_show_loading_instead_of_stale_engine() {
        let mut p = page(Cat::Model);
        let rows = p.build(&agent_app(), None, None);
        assert!(rows.iter().any(|r| r.control == Control::Busy && r.title.contains("Makelar Code's settings")));

        let mut p = page(Cat::Skills);
        let rows = p.build(&agent_app(), Some(&sample()), None);
        assert!(rows.iter().any(|r| r.control == Control::Busy && r.title.contains("Claude Code's customizations")));
    }

    #[test]
    fn sections_round_their_first_and_last_rows() {
        let mut p = page(Cat::General);
        let rows = p.build(&AppInfo::default(), None, None);
        let items: Vec<&Row> = rows.iter().filter(|r| r.kind == Kind::Item).collect();
        assert!(items[0].first && !items[0].last);
        // Mode, Frame monitor, Open at last message, Quitting.
        assert!(!items[2].last && items[3].last);
    }

    #[test]
    fn isolated_account_and_engine_pages_sign_in_in_settings_with_warning() {
        let mut app = agent_app();
        app.isolation = Some(IsoInfo {
            engines: vec![
                IsoEngineInfo { id: "claude".into(), label: "Claude Code".into(), version: Some("ready".into()), adding: false, account: "none".into(), masked: String::new(), subscription: true },
                IsoEngineInfo { id: "gemini".into(), label: "Gemini CLI".into(), version: None, adding: false, account: "none".into(), masked: String::new(), subscription: false },
            ],
            ..Default::default()
        });
        let s = sample();

        // Account & Plan for Claude Code in isolated mode: in-Settings Sign In (never Terminal) + container-only warning.
        let mut p = Page { engine: "claude".into(), ..page(Cat::Account) };
        let rows = p.build(&app, Some(&s), None);
        let sign_in = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Sign In…").expect("in-Settings Sign In button");
        assert_eq!(p.cmds[sign_in.cmd], Cmd::Local(Local::Iso("signin".into(), "claude".into())));
        assert!(!rows.iter().flat_map(|r| &r.buttons).any(|b| b.label.contains("Terminal")), "no Terminal sign-in when isolated");
        assert!(rows.iter().any(|r| r.status == Status::Warn && r.title.contains("isolated containers")));

        // Engine page for Claude Code in isolated mode: shows container section with Sign In and container-only footer.
        let mut p = Page { engine: "claude".into(), ..page(Cat::Engine) };
        let rows = p.build(&app, Some(&s), None);
        assert!(rows.iter().any(|r| r.kind == Kind::Header && r.title == "This Isolated Container"));
        assert!(rows.iter().flat_map(|r| &r.buttons).any(|b| b.label == "Sign In…"));
        assert!(rows.iter().any(|r| r.kind == Kind::Footer && r.title.contains("Container-only")));

        // acp:gemini maps to isolated gemini engine and offers Add to Container.
        let mut p = Page { engine: "acp:gemini".into(), ..page(Cat::Account) };
        let rows = p.build(&app, Some(&s), None);
        let add = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Add to Container").expect("Add to Container for gemini");
        assert_eq!(p.cmds[add.cmd], Cmd::Local(Local::Iso("add".into(), "gemini".into())));
    }
}
