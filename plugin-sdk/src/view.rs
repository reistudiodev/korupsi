//! Native UI for plugins: describe the panel as a tree of [`Node`]s and the
//! editor draws it with SwiftUI (no WebView, no extra processes).
//!
//! ```
//! use korupsi_plugin_sdk::view::*;
//!
//! let ui = vstack([
//!     scroll([text("Hello")]).stick_to_bottom(),
//!     hstack([
//!         text_field("input", "Message").on_submit("send"),
//!         button("Send", "send").prominent(),
//!     ]),
//! ]);
//! assert_eq!(ui.to_json()["type"], "vstack");
//! ```
//!
//! Inputs (`text_field`, `toggle`, `picker`) keep their value in the
//! editor while the user types; every action carries the current values,
//! keyed by the input's id.

use std::borrow::Cow;
use serde_json::{json, Map, Value};

/// One element of a plugin's panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub(crate) kind: &'static str,
    pub(crate) id: Option<String>,
    pub(crate) props: Map<String, Value>,
    pub(crate) children: Vec<Node>,
}

impl Node {
    fn new(kind: &'static str) -> Self {
        Node { kind, id: None, props: Map::new(), children: Vec::new() }
    }

    fn with_children(kind: &'static str, children: impl IntoIterator<Item = Node>) -> Self {
        Node { children: children.into_iter().collect(), ..Node::new(kind) }
    }

    fn prop(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.props.insert(key.to_string(), value.into());
        self
    }

    /// Stable identity: keeps rows and their state put when the list
    /// changes, and is the target of `ui::patch`. Inputs use their id as
    /// the key of their value.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    // ── Modifiers ────────────────────────────────────────────────────────

    /// Text style: "body", "headline", "title", "caption", "monospaced".
    pub fn font(self, style: &str) -> Self {
        self.prop("font", style)
    }

    /// "secondary", "tertiary", "accent", "onAccent", "red", "green", "orange".
    pub fn foreground(self, color: &str) -> Self {
        self.prop("foreground", color)
    }

    /// "accent", "fill" (a subtle neutral), "secondary", "red", "green", "orange".
    pub fn background(self, color: &str) -> Self {
        self.prop("background", color)
    }

    pub fn padding(self, points: f64) -> Self {
        self.prop("padding", points)
    }

    pub fn corner_radius(self, points: f64) -> Self {
        self.prop("cornerRadius", points)
    }

    /// Take the full width, placing the content "leading", "center" or "trailing".
    pub fn align(self, alignment: &str) -> Self {
        self.prop("align", alignment)
    }

    /// Keep to the chat's column when the panel fills a window (Vibe
    /// mode), centered, like the messages and the input box.
    pub fn column(self) -> Self {
        self.prop("column", true)
    }

    /// An hstack too wide for the panel scrolls sideways instead of
    /// widening it (a bar of attached files with long names).
    pub fn scroll_x(self) -> Self {
        self.prop("scrollX", true)
    }

    /// Stack spacing in points.
    pub fn spacing(self, points: f64) -> Self {
        self.prop("spacing", points)
    }

    /// Text the user can select and copy.
    pub fn selectable(self) -> Self {
        self.prop("selectable", true)
    }

    pub fn disabled(self, disabled: bool) -> Self {
        self.prop("disabled", disabled)
    }

    /// Tooltip.
    /// Leaves this node out when the panel fills a window and the host
    /// draws its own header there (Vibe mode).
    pub fn hidden_in_window(self) -> Self {
        self.prop("windowHidden", true)
    }

    /// A `progress` drawn as a small ring with its percentage (where the
    /// host supports it), running `action` when clicked.
    pub fn ring(self, action: &str) -> Self {
        self.prop("style", "ring").prop("action", action)
    }

    /// Drawn only while the pointer is over its row (a reply's actions),
    /// where the host supports it; always drawn elsewhere.
    pub fn hover_only(self) -> Self {
        self.prop("hoverOnly", true)
    }

    /// A composer's keys for the request waiting above it: with the field
    /// empty, Return runs `on_return` and Escape `on_escape` (either may be
    /// empty: the key does what it always does).
    pub fn prompt_keys(self, on_return: &str, on_escape: &str) -> Self {
        let node = if on_return.is_empty() { self } else { self.prop("emptyReturn", on_return) };
        if on_escape.is_empty() { node } else { node.prop("emptyEscape", on_escape) }
    }

    /// A composer's suggested next message: greyed in the empty field,
    /// Tab (or →) takes it (where the host supports it).
    pub fn suggestion(self, text: &str) -> Self {
        if text.is_empty() { self } else { self.prop("suggestion", text) }
    }

    /// A composer's sent messages, oldest first: with the field empty, ↑
    /// recalls the last one and further ↑ / ↓ walk through them (where the
    /// host supports it).
    pub fn history<'a>(self, prompts: impl IntoIterator<Item = &'a str>) -> Self {
        let items: Vec<Value> = prompts.into_iter().filter(|p| !p.trim().is_empty()).map(Value::from).collect();
        if items.is_empty() { self } else { self.prop("history", items) }
    }

    /// A composer's "send and go to next": ⌘⇧↩ (and ⌘↩ unless ⌘↩ is
    /// what sends) submits to `action` instead of `onSubmit`, with the same
    /// values; the plugin then opens a fresh draft.
    pub fn on_submit_and_next(self, action: &str) -> Self {
        if action.is_empty() { self } else { self.prop("onSubmitAndNext", action) }
    }

    /// A composer's ⌥↑: runs `action` (taking the last queued message back
    /// into the field to edit it).
    pub fn on_edit_last(self, action: &str) -> Self {
        if action.is_empty() { self } else { self.prop("onEditLast", action) }
    }

    /// A menu in a composer's toolbar opened by a picker shortcut: "model",
    /// "mode" or "effort" (the host binds the keys; ⌥⌘M, ⇧⌘A, ⇧⌘E).
    pub fn shortcut(self, picker: &str) -> Self {
        self.prop("shortcut", picker)
    }

    pub fn help(self, text: &str) -> Self {
        self.prop("help", text)
    }

    /// Button style: the window's primary action.
    pub fn prominent(self) -> Self {
        self.prop("style", "prominent")
    }

    /// Button style: icon-like, no bezel.
    pub fn borderless(self) -> Self {
        self.prop("style", "borderless")
    }

    /// Button: one that deletes or can't be undone (drawn red). Section
    /// inside a card: a red-edged box (a danger zone).
    pub fn destructive(self) -> Self {
        self.prop("style", "destructive")
    }

    /// SF Symbol shown in a button or label.
    pub fn icon(self, system_name: &str) -> Self {
        self.prop("systemImage", system_name)
    }

    /// Text field: action sent when the user presses Return (⌘Return for a
    /// multi-line field).
    pub fn on_submit(self, action: &str) -> Self {
        self.prop("onSubmit", action)
    }

    /// Text field that grows to `max_lines` lines.
    pub fn multiline(self, max_lines: u32) -> Self {
        self.prop("lines", max_lines)
    }

    /// Button with an icon: show only the icon (the text stays its
    /// accessibility name; add `help` for the tooltip).
    pub fn icon_only(self) -> Self {
        self.prop("iconOnly", true)
    }

    /// Text field whose characters are hidden (passwords, API keys).
    pub fn secure(self) -> Self {
        self.prop("secure", true)
    }

    /// Toggle / picker: action sent whenever the value changes.
    pub fn on_change(self, action: &str) -> Self {
        self.prop("onChange", action)
    }

    /// Initial value of an input (only used until the user edits it; change
    /// it later with `ui::set_values`).
    pub fn value(self, value: impl Into<Value>) -> Self {
        self.prop("value", value)
    }

    /// Disclosure: start open.
    pub fn expanded(self) -> Self {
        self.prop("expanded", true)
    }

    /// Disclosure / accordion: open when `open` is true.
    pub fn expanded_if(self, open: bool) -> Self {
        if open { self.prop("expanded", true) } else { self }
    }

    /// Composer: work is running (send becomes Stop).
    pub fn busy(self, busy: bool) -> Self {
        self.prop("busy", busy)
    }

    /// Composer: action of the Stop button while busy.
    pub fn stop_action(self, action: &str) -> Self {
        self.prop("stopAction", action)
    }

    /// Composer: while busy, Return still sends what's typed (the plugin
    /// queues it); the button sends too, and stops once the field is empty.
    pub fn queue_while_busy(self) -> Self {
        self.prop("queueWhileBusy", true)
    }

    /// Composer: ↩ adds a line and ⌘↩ sends (instead of ↩ sending).
    pub fn send_with_command_return(self, on: bool) -> Self {
        if on { self.prop("sendWithCommandReturn", true) } else { self }
    }

    /// Composer: whether sending scrolls the panel to the bottom (it does
    /// unless this is false).
    pub fn scroll_on_send(self, on: bool) -> Self {
        if on { self } else { self.prop("scrollOnSend", false) }
    }

    /// Composer: what the editor context chip may show: the open file (with
    /// no selection) and the selection. Both by default.
    pub fn editor_context_parts(self, file: bool, selection: bool) -> Self {
        let node = if file { self } else { self.prop("contextFile", false) };
        if selection { node } else { node.prop("contextSelection", false) }
    }

    /// Composer: a microphone button for macOS Dictation into the field.
    pub fn dictation(self) -> Self {
        self.prop("dictation", true)
    }

    /// Composer: the microphone records instead (tap to start and stop,
    /// hold to talk); the host sends the recording's path (`path`) to
    /// `action`. Off: the system's dictation.
    pub fn dictation_record(self, on: bool) -> Self {
        if on { self.prop("dictationRecord", "voice_transcribe") } else { self }
    }

    /// Composer: whether "@" lists files `.gitignore` ignores too (it
    /// doesn't unless this is false).
    pub fn mentions_respect_gitignore(self, respect: bool) -> Self {
        if respect { self } else { self.prop("mentionsRespectGitIgnore", false) }
    }

    /// Composer: files (not images) and folders dropped on it go to
    /// `action`, with `path` / `paths` in its values.
    pub fn on_attach_file(self, action: &str) -> Self {
        self.prop("onAttachFile", action)
    }

    /// Composer: typing `trigger` ("/") at the start opens a list of
    /// `completions`, filtered as the user types (in the editor, no round
    /// trip). ↑↓ pick, Return or Tab puts `trigger + name + " "` in the
    /// field, Esc closes.
    pub fn completions<'a>(self, trigger: &str, completions: impl IntoIterator<Item = Completion<'a>>) -> Self {
        let items: Vec<Value> = completions
            .into_iter()
            .map(|c| json!({ "name": c.name, "detail": c.detail, "hint": c.hint }))
            .collect();
        self.prop("trigger", trigger).prop("completions", items)
    }

    /// Composer: typing "@" lists the workspace's files (the editor lists
    /// and filters them; the plugin only gets what the user picks), inserted
    /// as `@path `.
    pub fn file_mentions(self) -> Self {
        self.prop("fileMentions", true)
    }

    /// Composer: more to list when a word starts with a trigger ("#" pull
    /// requests, "@thread:…"), each `(trigger, name, detail)`, inserted as
    /// `trigger + name + " "`; "@" ones come before the files.
    pub fn mentions(self, items: impl IntoIterator<Item = (String, String, String)>) -> Self {
        let items: Vec<Value> = items.into_iter().map(|(t, n, d)| json!({ "trigger": t, "name": n, "detail": d })).collect();
        self.prop("mentions", items)
    }

    /// Composer: a paste holding API keys (`keys::split`) doesn't go in
    /// the field; `action` gets `pasted_keys` (`[{name, value}]`) and
    /// `pasted_rest` (the other lines) instead.
    pub fn on_paste_keys(self, action: &str) -> Self {
        self.prop("onPasteKeys", action)
    }

    /// Composer: picking a mention of `trigger` from the list puts it in
    /// the field, then sends `action:<name>` with the values (the field's
    /// text included), so the plugin can replace it (`:skill` → the skill's
    /// instructions).
    pub fn mention_expand(self, trigger: &str, action: &str) -> Self {
        self.prop("mentionExpand", json!({ "trigger": trigger, "action": action }))
    }

    /// Composer: a chip with the active file or selection ("main.rs:10–20"),
    /// sent along unless the user clicks it away: the submit action's values
    /// then hold `<id>Context` = "src/main.rs#L10-20" (or just the path).
    /// Shown only when the plugin has editor access (`"editor": "read"`).
    pub fn editor_context(self) -> Self {
        self.prop("editorContext", true)
    }

    /// Composer: image file paths currently attached to the composer.
    pub fn images<'a>(self, paths: impl IntoIterator<Item = &'a str>) -> Self {
        let items: Vec<Value> = paths.into_iter().map(Value::from).collect();
        self.prop("images", items)
    }

    pub fn width(self, w: f64) -> Self {
        self.prop("width", w)
    }

    pub fn height(self, h: f64) -> Self {
        self.prop("height", h)
    }

    /// Menu / activity: muted text after the title ("Opus 5.5  Medium").
    pub fn subtitle(self, text: &str) -> Self {
        // `activity` reads it as its detail.
        if self.kind == "activity" {
            return self.prop("detail", text);
        }
        self.prop("subtitle", text)
    }

    /// Timeline step: dot color ("green", "red", "gray", "accent").
    pub fn dot(self, color: &str) -> Self {
        self.prop("dot", color)
    }

    /// Timeline step: the dot breathes (in progress).
    pub fn pulse(self) -> Self {
        self.prop("pulse", true)
    }

    /// Text: at most `n` lines, then "…".
    pub fn max_lines(self, n: u32) -> Self {
        self.prop("maxLines", n)
    }

    /// Show a copy button that copies this node's text to clipboard.
    pub fn copyable(self) -> Self {
        self.prop("copyable", true)
    }

    /// A thin border around the node (use with `corner_radius`).
    pub fn bordered(self) -> Self {
        self.prop("bordered", true)
    }

    /// hstack: line children up at the top instead of the middle.
    pub fn top_aligned(self) -> Self {
        self.prop("valign", "top")
    }

    /// Menu: draw as a small capsule.
    pub fn chip(self) -> Self {
        self.prop("chip", true)
    }

    /// Picker: `"menu"` (default), `"radio"` (a radio group: few, mutually
    /// exclusive choices that benefit from being seen at once),
    /// `"segmented"`, `"inline"`, `"tabs"` (underlined, to switch what's
    /// shown under it) or `"swatches"` (values are "#RRGGBB" colors).
    pub fn picker_style(self, style: &str) -> Self {
        self.prop("pickerStyle", style)
    }

    /// Toggle: a checkbox before its label (one of several choices) rather
    /// than a switch after it.
    pub fn checkbox(self) -> Self {
        self.prop("toggleStyle", "checkbox")
    }

    /// Toggle: a capsule that lights up when on (one of several picks shown
    /// side by side, as departments or bots), rather than a switch.
    pub fn chip_toggle(self) -> Self {
        self.prop("toggleStyle", "chip")
    }

    /// Option-card picker: how many cards to a row (3 by default).
    pub fn columns(self, n: u32) -> Self {
        self.prop("columns", n)
    }

    /// Text or label: drawn as a small colored capsule (a status) in the
    /// `foreground` color.
    pub fn pill(self) -> Self {
        self.prop("pill", true)
    }

    /// Section: an explanation under its box, as System Settings puts one.
    /// Card or segmented picker, or text field, in a form: a hint under its
    /// label. Accordion: a line describing it, first in its content.
    pub fn footer(self, text: &str) -> Self {
        self.prop("footer", text)
    }

    /// hstack in a form: starts where the fields do, past the label column
    /// (the picks or a hint under a picker).
    pub fn under_fields(self) -> Self {
        self.prop("formIndent", true)
    }

    /// hstack in a form: `label` (and `hint` under it, "" for none) in the
    /// form's label column, the stack's children where the fields are.
    pub fn labeled(self, label: &str, hint: &str) -> Self {
        self.prop("formLabel", label).prop("formHint", hint)
    }

    /// Button in a menu: show a checkmark (the current choice).
    pub fn checked(self, checked: bool) -> Self {
        self.prop("checked", checked)
    }

    /// Attaches a context menu to the node (e.g. right-click on user messages).
    pub fn context_menu<'a>(self, items: impl IntoIterator<Item = MenuItem<'a>>) -> Self {
        let menu_json: Vec<Value> = items
            .into_iter()
            .map(|item| {
                let mut v = json!({ "text": item.text.as_ref(), "action": item.action.as_ref() });
                if let Some(img) = item.system_image {
                    v["systemImage"] = Value::String(img.into_owned());
                }
                if item.destructive {
                    v["destructive"] = Value::Bool(true);
                }
                v
            })
            .collect();
        self.prop("contextMenu", menu_json)
    }

    /// Scroll view: keep the last child in view as children are added (chat logs).
    pub fn stick_to_bottom(self) -> Self {
        self.prop("anchor", "bottom")
    }

    /// Chat log showing part of a longer list: `action` runs as the user
    /// nears the top. The panel keeps what's on screen in place when the
    /// children change.
    pub fn on_reach_top(self, action: &str) -> Self {
        self.prop("onReachTop", action)
    }

    /// The chat's rows are in the chat log at `path` (`chatlog`): the editor
    /// reads them from there instead of this node's children.
    pub fn chat_log(self, path: &str) -> Self {
        self.prop("chatLog", path)
    }

    /// Chat log not showing the newest children: `action` runs as the user
    /// nears the bottom, `latest` when they ask for the end of the list.
    pub fn on_reach_bottom(self, action: &str, latest: &str) -> Self {
        self.prop("onReachBottom", action).prop("onJumpToEnd", latest)
    }

    /// Drops, anywhere below, every node whose `action` `keep` refuses, and
    /// such entries of context menus: what the plugin can't offer right now
    /// doesn't show as a button that does nothing.
    pub fn retain_actions(mut self, keep: &dyn Fn(&str) -> bool) -> Node {
        if let Some(Value::Array(items)) = self.props.get_mut("contextMenu") {
            items.retain(|item| item["action"].as_str().is_none_or(keep));
        }
        self.children = std::mem::take(&mut self.children)
            .into_iter()
            .filter(|child| child.props.get("action").and_then(Value::as_str).is_none_or(keep))
            .map(|child| child.retain_actions(keep))
            .collect();
        self
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "type": self.kind });
        if let Some(id) = &self.id {
            v["id"] = Value::String(id.clone());
        }
        if !self.props.is_empty() {
            v["props"] = Value::Object(self.props.clone());
        }
        if !self.children.is_empty() {
            v["children"] = Value::Array(self.children.iter().map(Node::to_json).collect());
        }
        v
    }
}

/// One entry of a composer's [`Node::completions`] list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Completion<'a> {
    /// Inserted after the trigger ("compact").
    pub name: &'a str,
    /// One line under the name.
    pub detail: &'a str,
    /// Muted after the name: what it takes ("<instructions>"), or "".
    pub hint: &'a str,
}

/// One entry of a node's [`Node::context_menu`].
#[derive(Debug, Clone, PartialEq)]
pub struct MenuItem<'a> {
    pub text: Cow<'a, str>,
    pub action: Cow<'a, str>,
    pub system_image: Option<Cow<'a, str>>,
    pub destructive: bool,
}

impl<'a> MenuItem<'a> {
    pub fn new(text: impl Into<Cow<'a, str>>, action: impl Into<Cow<'a, str>>) -> Self {
        MenuItem {
            text: text.into(),
            action: action.into(),
            system_image: None,
            destructive: false,
        }
    }

    /// Open in ▸: the editor fills it with the code editors installed
    /// there (VS Code, Cursor, Zed, JetBrains…) and opens `path` (from the
    /// workspace, or absolute) at `line` in the one picked. Only in a
    /// `context_menu`; editors that don't offer it leave it out.
    pub fn open_in(path: &str, line: Option<u32>) -> MenuItem<'static> {
        let action = match line {
            Some(n) if n > 0 => format!("host:open-in:{path}#L{n}"),
            _ => format!("host:open-in:{path}"),
        };
        MenuItem::new("Open in", action).icon("arrow.up.forward.app")
    }

    pub fn icon(mut self, system_image: impl Into<Cow<'a, str>>) -> Self {
        self.system_image = Some(system_image.into());
        self
    }

    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

// ── Layout ───────────────────────────────────────────────────────────────

pub fn vstack(children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("vstack", children)
}

pub fn hstack(children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("hstack", children)
}

/// Scrollable column; children are laid out lazily.
pub fn scroll(children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("scroll", children)
}

/// Native source list (sidebar style), one row per child.
pub fn list(children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("list", children)
}

/// A titled group, inside a `list` or `form`.
pub fn section(title: &str, children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("section", children).prop("title", title)
}

/// Settings-style form (labels on the left).
pub fn form(children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("form", children)
}

pub fn spacer() -> Node {
    Node::new("spacer")
}

pub fn divider() -> Node {
    Node::new("divider")
}

// ── Content ──────────────────────────────────────────────────────────────

pub fn text(text: &str) -> Node {
    Node::new("text").prop("text", text)
}

/// Markdown (inline styles, links, code).
pub fn markdown(source: &str) -> Node {
    Node::new("markdown").prop("text", source)
}

/// A table: a header row and rows of cells (inline Markdown each).
pub fn table(header: &[String], rows: &[Vec<String>]) -> Node {
    Node::new("table").prop("header", header.to_vec()).prop("rows", rows.to_vec())
}

/// A code block: monospaced, selectable, scrolls sideways.
pub fn code(source: &str) -> Node {
    Node::new("code").prop("text", source)
}

/// An action the host runs itself instead of sending it back: `text` goes
/// into the composer's field (e.g. "@" to mention a file), which takes the
/// focus.
pub fn insert_action(text: &str) -> String {
    format!("host:insert:{text}")
}

/// An action that shows the host's inspector on `tab` ("changes", "tasks",
/// "plan", "context"), where it has one.
pub fn inspect_action(tab: &str) -> String {
    format!("host:inspect:{tab}")
}

/// An action that shows the host's Settings on `category` ("makelar",
/// "permissions"…), where it has its own Settings page.
pub fn settings_action(category: &str) -> String {
    format!("host:settings:{category}")
}

/// A collapsible section (closed unless `.expanded()`).
pub fn disclosure(title: &str, children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("disclosure", children).prop("title", title)
}

/// A collapsible accordion section with an icon badge, right-aligned
/// `.subtitle(...)` summary, optional `.dot(...)` status indicator, and
/// optional `.on_change(...)` controlled toggle action.
pub fn accordion(title: &str, children: impl IntoIterator<Item = Node>) -> Node {
    disclosure(title, children).prop("style", "accordion")
}

/// Text with an SF Symbol.
pub fn label(title: &str, system_image: &str) -> Node {
    Node::new("label").prop("text", title).prop("systemImage", system_image)
}

/// An SF Symbol.
pub fn image(system_name: &str) -> Node {
    Node::new("image").prop("systemImage", system_name)
}

/// An image loaded from a local file path.
pub fn image_file(path: &str) -> Node {
    Node::new("image").prop("path", path)
}

/// Spinner, or a bar when `fraction` is given (0…1).
pub fn progress(fraction: Option<f64>) -> Node {
    let node = Node::new("progress");
    match fraction {
        Some(f) => node.prop("value", f),
        None => node,
    }
}

/// Native empty state: icon, title and description.
pub fn empty_state(title: &str, system_image: &str, description: &str) -> Node {
    Node::new("empty").prop("text", title).prop("systemImage", system_image).prop("description", description)
}

/// An empty state showing the plugin's logo above the title: `logo` is
/// relative to the plugin's folder ("assets/logo.png"), and `system_image`
/// is drawn if the file can't be found.
pub fn empty_state_with_logo(title: &str, logo: &str, system_image: &str, description: &str) -> Node {
    let node = empty_state(title, system_image, description);
    let path = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(logo)));
    match path.and_then(|p| p.to_str().map(str::to_string)) {
        Some(path) => node.prop("logo", path),
        None => node,
    }
}

// ── Controls ─────────────────────────────────────────────────────────────

/// A chat input box: a growing text field (its value under `input_id`)
/// with a toolbar inside the box. `children` go in the toolbar — before a
/// `spacer()` on the left, after it on the right — followed by the send
/// button. Set `.on_submit(action)`, and `.busy(true)` + `.stop_action(…)`
/// to turn send into Stop while working.
pub fn composer(input_id: &str, placeholder: &str, children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("composer", children).id(input_id).prop("placeholder", placeholder)
}

/// A pop-up menu whose label is `title` (usually the current choice);
/// `children` are its items (buttons, sections, dividers). Mark the current
/// item with `.checked(true)`.
pub fn menu(title: &str, children: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("menu", children).prop("text", title)
}

/// Steps joined by a vertical line, each with a dot (`.dot(color)` on the
/// step; `.pulse()` while it's in progress).
pub fn timeline(steps: impl IntoIterator<Item = Node>) -> Node {
    Node::with_children("timeline", steps)
}

/// What's happening right now: an animated mark, `text`, then a muted
/// `.subtitle(…)` (elapsed time, tokens…).
pub fn activity(text: &str) -> Node {
    Node::new("activity").prop("text", text)
}

/// The day of `epoch_secs` as a date line: "Today", "Yesterday", or the
/// date in the user's format.
pub fn day(epoch_secs: f64) -> Node {
    Node::new("time").prop("epoch", epoch_secs).prop("format", "day")
}

/// A time of day in the user's format, from seconds since 1970.
pub fn time(epoch_secs: f64) -> Node {
    Node::new("time").prop("epoch", epoch_secs)
}

/// A button that sends `action` to `App::on_action`.
pub fn button(label: &str, action: &str) -> Node {
    Node::new("button").prop("text", label).prop("action", action)
}

/// A text field; its value arrives in every action under `id`.
pub fn text_field(id: &str, placeholder: &str) -> Node {
    Node::new("textfield").id(id).prop("placeholder", placeholder)
}

pub fn toggle(id: &str, label: &str) -> Node {
    Node::new("toggle").id(id).prop("text", label)
}

/// One option of a [`card_picker`]: a card with a title, a line under it,
/// an SF Symbol and a status dot ("green", "orange", "red" or "").
#[derive(Clone, Copy, Debug, Default)]
pub struct PickerCard<'a> {
    pub value: &'a str,
    pub label: &'a str,
    pub subtitle: &'a str,
    pub icon: &'a str,
    pub dot: &'a str,
}

/// A choice shown as cards, all at once (an engine, a trust level). Where
/// cards aren't drawn it is a pop-up menu of the same options.
pub fn card_picker(id: &str, label: &str, options: &[PickerCard]) -> Node {
    let options: Vec<Value> = options
        .iter()
        .map(|o| json!({ "value": o.value, "label": o.label, "subtitle": o.subtitle, "icon": o.icon, "dot": o.dot }))
        .collect();
    Node::new("picker").id(id).prop("text", label).prop("options", options).prop("pickerStyle", "cards")
}

/// A figure: a small label with an SF Symbol, its value large under it.
/// Several in an `hstack` read as a row of tiles.
pub fn stat(label_text: &str, system_image: &str, value: &str) -> Node {
    vstack([label(label_text, system_image).font("caption").foreground("secondary"), text(value).font("title")]).prop("stat", true)
}

/// An avatar: `initial` on a rounded square of `color_hex` ("#8B7CF6").
pub fn avatar(initial: &str, color_hex: &str) -> Node {
    text(initial).font("title").prop("avatar", color_hex)
}

/// A pop-up menu of `(value, label)` options.
pub fn picker(id: &str, label: &str, options: &[(&str, &str)]) -> Node {
    let options: Vec<Value> = options.iter().map(|(v, l)| json!({ "value": v, "label": l })).collect();
    Node::new("picker").id(id).prop("text", label).prop("options", options)
}

#[cfg(test)]
mod tests {

    #[test]
    fn retain_actions_drops_refused_buttons_and_menu_entries() {
        let root = vstack([
            button("Keep", "keep"),
            hstack([button("Drop", "drop:1"), text("stays")]),
            text("row").context_menu([MenuItem::new("Keep", "keep"), MenuItem::new("Drop", "drop:2")]),
        ])
        .retain_actions(&|action| !action.starts_with("drop"));
        let json = root.to_json().to_string();
        assert!(json.contains("\"keep\"") && json.contains("stays"), "{json}");
        assert!(!json.contains("drop"), "{json}");
    }

    use super::*;

    #[test]
    fn builds_the_wire_format() {
        let ui = vstack([
            text("hi").font("headline").id("t"),
            text_field("input", "Message").on_submit("send").multiline(4),
            button("Send", "send").prominent().disabled(true),
        ])
        .spacing(8.0);
        assert_eq!(
            ui.to_json(),
            json!({
                "type": "vstack",
                "props": { "spacing": 8.0 },
                "children": [
                    { "type": "text", "id": "t", "props": { "text": "hi", "font": "headline" } },
                    { "type": "textfield", "id": "input",
                      "props": { "placeholder": "Message", "onSubmit": "send", "lines": 4 } },
                    { "type": "button", "props": { "text": "Send", "action": "send", "style": "prominent", "disabled": true } },
                ]
            })
        );
    }

    #[test]
    fn leaf_nodes_have_no_children_key() {
        assert_eq!(spacer().to_json(), json!({ "type": "spacer" }));
    }
}
