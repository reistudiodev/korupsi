//! A plugin's view tree (`plugin-sdk/src/view.rs`) as rows Slint can draw
//! from one list: Slint can't build nested elements from data, so vertical
//! containers are walked into rows and a horizontal stack becomes one row
//! of inline items. What a stack inside a row holds is joined into one
//! item. Boxes (`background`, `bordered`) mark their rows as a card run,
//! drawn as one box (first/middle/last), as the Markdown preview's tables.

use std::collections::HashSet;

use serde_json::{Map, Value};

/// One row. `kind`: what the row draws (see `RowKind`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    pub depth: usize,
    pub text: String,
    /// A short label in a left column beside the text ("IN", "OUT").
    pub label: String,
    /// Inline Markdown (markdown nodes), else plain.
    pub markdown: bool,
    pub sub: String,
    pub font: String,
    pub fg: String,
    pub align: String,
    pub action: String,
    pub id: String,
    pub value: String,
    pub placeholder: String,
    pub style: String,
    pub dot: String,
    pub disabled: bool,
    pub busy: bool,
    pub checked: bool,
    pub stop_action: String,
    /// The composer shows a microphone (where this OS has dictation to start).
    pub dictation: bool,
    /// The microphone records instead, the recording's path going to this
    /// action (`dictationRecord`); "" = system dictation.
    pub dictation_record: String,
    /// The composer sends while busy too (the plugin queues it).
    pub queue: bool,
    /// A row of items too wide for the panel scrolls sideways instead of
    /// widening it (`scrollX`, an attached-files bar).
    pub scroll_x: bool,
    /// The composer's attached images (paths), and the actions a dropped
    /// image and another dropped file go to (`path` / `paths` in values).
    pub images: Vec<String>,
    pub attach_image: String,
    pub attach_file: String,
    /// Where a paste holding API keys goes (`onPasteKeys`).
    pub paste_keys: String,
    /// The composer's completions: typing `trigger` first lists `commands`
    /// (name, detail, hint); with `file_mentions`, "@" lists the workspace's
    /// files (`.gitignore`d ones too with `mentions_ignored`).
    pub trigger: String,
    pub commands: Vec<(String, String, String)>,
    /// More to list by trigger: (trigger, name, detail).
    pub mentions: Vec<(String, String, String)>,
    pub file_mentions: bool,
    pub mentions_ignored: bool,
    /// `(trigger, action)`: picking such a mention also sends
    /// `action:<name>` (`mentionExpand`).
    pub mention_expand: Option<(String, String)>,
    pub items: Vec<Item>,
    /// Card run: 0 none, 1 alone, 2 first, 3 middle, 4 last.
    pub card: u8,
    /// The card's look, from the node that made it (as DeclarativeUI's
    /// NodeStyle): fill name, 1px border, corner radius, padding.
    pub card_bg: String,
    pub card_border: bool,
    pub card_radius: f32,
    pub card_pad: f32,
    /// "trailing": the card hugs its text at the right, as a sent chat
    /// bubble (the card node's `align`); else it spans the row.
    pub card_align: String,
    /// A box inside a card (a section in a card: the web mockup's `.box`):
    /// 0 none, 1 alone, 2 first, 3 middle, 4 last; it starts at `box_depth`,
    /// "danger" draws it red.
    pub boxed: u8,
    pub box_depth: usize,
    pub box_style: String,
    /// A line above the row: the next part of its box.
    pub sep: bool,
    /// SF Symbol of a label (drawn as its Lucide look-alike).
    pub icon: String,
    /// What Copy takes when `text` is only part of it (a cut or a chunk).
    pub copy: String,
    pub image_w: f32,
    pub image_h: f32,
    /// A text field's height in lines (`multiline`); 0 or 1 is one line.
    pub lines: u32,
    /// The right-click menu of the node the row came from (`contextMenu`,
    /// the nearest one around it), and that node's path: the rows of one
    /// message share both.
    pub menu: Vec<MenuEntry>,
    pub group: String,
    /// A menu entry `host:open-in:<path>[#L<line>]`: the app
    /// draws it as Open in ▸ with the code editors installed here.
    pub open_in: String,
    /// Drawn only while the pointer is over its group's rows (`hoverOnly`:
    /// a reply's Copy / Rewind / Fork), else over the row itself.
    pub hover_only: bool,
    /// The timeline dot breathes (`pulse`: a step in progress).
    pub pulse: bool,
    /// A text field whose characters are hidden (`secure`: API keys).
    pub secure: bool,
    /// Composer: ↩ adds a line and ⌘↩ / Ctrl+↩ sends
    /// (`sendWithCommandReturn`).
    pub send_cmd_return: bool,
    /// Composer: sending leaves the chat where it is (`scrollOnSend` false).
    pub keep_scroll: bool,
    /// Composer: with the field empty, Return / Escape run these
    /// (`emptyReturn` / `emptyEscape`: answering the request above it).
    pub empty_return: String,
    pub empty_escape: String,
    /// Composer: the suggested next message (`suggestion`), greyed in the
    /// empty field; Tab takes it.
    pub suggestion: String,
    /// Composer: sent messages, oldest first (`history`): ↑ in the empty
    /// field recalls them.
    pub history: Vec<String>,
    /// Composer: ⌘⇧↩'s action, send and go to a new draft (`onSubmitAndNext`).
    pub submit_next: String,
    /// Composer: ⌥↑'s action, edit the last queued message (`onEditLast`).
    pub edit_last: String,
    /// Composer: offer the active file / selection as a chip
    /// (`editorContext`), less the file (`contextFile` false) or the
    /// selection (`contextSelection` false).
    pub editor_context: bool,
    pub context_no_file: bool,
    pub context_no_selection: bool,
}

/// One entry of a right-click menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuEntry {
    pub text: String,
    pub action: String,
    pub destructive: bool,
}

/// A context menu entry the app expands into Open in ▸ (its path after it).
pub const HOST_OPEN_IN: &str = "host:open-in:";

/// Open in ▸'s pick: `OPEN_IN <path> \n <editor>` (the app opens it).
pub const OPEN_IN: &str = "\u{1}open-in:";

/// A node's `contextMenu` entries (empty when it has none).
fn context_menu(p: &Map<String, Value>) -> Vec<MenuEntry> {
    p.get("contextMenu")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let text = e["text"].as_str()?.to_owned();
            let action = e["action"].as_str()?.to_owned();
            (!text.is_empty() && !action.is_empty()).then(|| MenuEntry { text, action, destructive: e["destructive"].as_bool().unwrap_or(false) })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowKind {
    #[default]
    Text,
    Code,
    Divider,
    /// A horizontal stack: `items`.
    Row,
    TextField,
    Composer,
    Button,
    Empty,
    Activity,
    Heading,
    /// A disclosure or menu header; `action` is its toggle key.
    Toggle,
    Table,
    /// Pictures from files (`images`), side by side, each at most
    /// `image_w` × `image_h` points.
    Image,
}

/// One item of a horizontal row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub kind: ItemKind,
    pub text: String,
    pub action: String,
    pub id: String,
    pub value: String,
    pub font: String,
    pub fg: String,
    pub style: String,
    pub disabled: bool,
    pub checked: bool,
    /// Takes the row's room left over.
    pub grow: bool,
    /// SF Symbol (drawn as its Lucide look-alike).
    pub icon: String,
    /// `maxLines` (0 = no limit): 1 keeps it on one line, cut with "…".
    pub max_lines: u32,
    /// From a markdown node: its text reads as inline Markdown.
    pub markdown: bool,
    /// A text field whose characters are hidden (`secure`).
    pub secure: bool,
    /// A composer menu's picker shortcut ("model", "mode", "effort").
    pub shortcut: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    #[default]
    Text,
    Button,
    /// Opens its items below the row; `action` is its toggle key.
    Menu,
    Spacer,
    Toggle,
    Activity,
    TextField,
}

/// The prefix of the actions that open a menu or disclosure (handled by
/// the app, not sent to the plugin).
pub const TOGGLE: &str = "\u{1}toggle:";

/// The prefix of a code block's Copy: its text goes to the clipboard (the
/// app does it).
pub const COPY: &str = "\u{1}copy:";

/// Clicked outside the open drop-down: it closes.
pub const CLOSE_MENUS: &str = "\u{1}close-menus";
/// The composer's microphone: start the system's dictation into it.
pub const DICTATE: &str = "\u{1}dictate";
/// The microphone pressed and let go, when it records (`dictation_record`).
pub const DICTATE_DOWN: &str = "\u{1}dictate-down";
pub const DICTATE_UP: &str = "\u{1}dictate-up";
/// A link clicked in a row's text (`korupsi-host-link:<url>`): the host
/// follows it (`korupsi-action:` links are the plugin's own actions).
pub const LINK: &str = "korupsi-host-link:";

struct Walker<'a> {
    /// Leave out the conversation menu: the host lists conversations
    /// itself (Vibe's sidebar).
    hide_conversations: bool,
    values: &'a Map<String, Value>,
    expanded: &'a HashSet<String>,
    rows: Vec<Row>,
    /// Card ids of the rows, parallel to `rows` (0 = none).
    cards: Vec<u32>,
    next_card: u32,
    /// Each card's look, by card id - 1.
    styles: Vec<CardStyle>,
    /// The open drop-down's entries: drawn floating over the panel, not
    /// pushing the rows below it down.
    menu: Vec<Row>,
    /// Inside a `form`: a field in a section shows its placeholder as a
    /// label on its left, as a macOS grouped form does.
    form: bool,
    /// Box ids of the rows, parallel to `rows` (0 = none), each box's
    /// (style, depth), the box rows go in now, and a line owed to the next.
    boxes: Vec<u32>,
    box_looks: Vec<(String, usize)>,
    cur_box: u32,
    pending_sep: bool,
    /// The right-click menu of the nearest node around with one, and that
    /// node's path (each row pushed takes them).
    ctx_menu: Vec<MenuEntry>,
    ctx_group: String,
    /// Inside a `hoverOnly` node.
    hover: bool,
}

#[derive(Clone, Default)]
struct CardStyle {
    bg: String,
    border: bool,
    radius: f32,
    pad: f32,
    align: String,
}

#[cfg(test)]
fn flatten(root: &Value, values: &Map<String, Value>, expanded: &HashSet<String>) -> Vec<Row> {
    flatten_with_menu(root, values, expanded, false).0
}

/// The rows, and the open drop-down's entries.
fn flatten_with_menu(root: &Value, values: &Map<String, Value>, expanded: &HashSet<String>, hide_conversations: bool) -> (Vec<Row>, Vec<Row>) {
    let mut w = Walker::new(hide_conversations, values, expanded);
    w.node(root, 0, "0", 0);
    let menu = std::mem::take(&mut w.menu);
    (w.finish(), menu)
}

/// The panel in three parts, as the macOS app lays out a chat: what comes
/// before the root's `scroll` stays on top, the scroll scrolls, what comes
/// after (the composer) stays at the bottom. Without a scroll it all scrolls.
#[derive(Default)]
pub struct Panes {
    pub header: Vec<Row>,
    pub body: Vec<Row>,
    pub footer: Vec<Row>,
    /// The body keeps to its end as rows arrive (`anchor: bottom`).
    pub stick_to_bottom: bool,
    /// The open drop-down's entries (floating; empty when none is open).
    pub menu: Vec<Row>,
    /// What the body asks for at its top (`onReachTop`: older messages)
    /// and at its end (`onReachBottom`: newer ones); "" for none.
    pub reach_top: String,
    pub reach_bottom: String,
    /// The body's rows are in this chat log (`chatLog`), read by
    /// `chat_log`; "" when they came in the tree.
    pub chat_log: String,
}

/// One row of a chat log as rows. Its `id` names it for open/closed, so a
/// "Show all" stays open as rows come and go above it.
pub fn log_row(node: &Value, id: &str, values: &Map<String, Value>, expanded: &HashSet<String>, hide_conversations: bool) -> (Vec<Row>, Vec<Row>) {
    let mut w = Walker::new(hide_conversations, values, expanded);
    w.node(node, 0, id, 0);
    let menu = std::mem::take(&mut w.menu);
    (w.finish(), menu)
}

/// `node` is or holds a node of type `kind`.
fn has_type(node: &Value, kind: &str) -> bool {
    node["type"] == kind || children(node).iter().any(|c| has_type(c, kind))
}

pub fn panes(root: &Value, values: &Map<String, Value>, expanded: &HashSet<String>, hide_conversations: bool) -> Panes {
    // A screen wrapped in a vstack under a banner (a plugin's toast:
    // `vstack[banner, divider, vstack[scroll, composer]]`) splits as if
    // unwrapped, so its scroll is still the body and the composer the footer.
    let mut kids: Vec<(&Value, String)> = Vec::new();
    for (i, c) in children(root).iter().enumerate() {
        if root["type"] == "vstack" && c["type"] == "vstack" && children(c).iter().any(|k| k["type"] == "scroll") {
            kids.extend(children(c).iter().enumerate().map(|(j, k)| (k, format!("0.{i}.{j}"))));
        } else {
            kids.push((c, format!("0.{i}")));
        }
    }
    // The body is the root's `scroll`. Without one (a new chat's welcome,
    // before the history is read) it's the node above the composer, so the
    // composer stays at the bottom instead of following the welcome text
    // and then jumping down when the chat list arrives.
    let split = if root["type"] == "vstack" {
        kids.iter().position(|(c, _)| c["type"] == "scroll").or_else(|| match kids.len() {
            n if n >= 2 && has_type(kids[n - 1].0, "composer") => Some(n - 2),
            _ => None,
        })
    } else {
        None
    };
    let Some(at) = split else {
        let (body, menu) = flatten_with_menu(root, values, expanded, hide_conversations);
        return Panes { header: Vec::new(), body, footer: Vec::new(), stick_to_bottom: false, menu, ..Panes::default() };
    };
    let mut menu = Vec::new();
    let mut part = |range: std::ops::Range<usize>| {
        let mut w = Walker::new(hide_conversations, values, expanded);
        for (node, path) in &kids[range] {
            w.node(node, 0, path, 0);
        }
        menu.append(&mut w.menu);
        w.finish()
    };
    let (header, body, footer) = (part(0..at), part(at..at + 1), part(at + 1..kids.len()));
    let p = props(kids[at].0);
    Panes {
        header,
        body,
        footer,
        stick_to_bottom: p.get("anchor").and_then(Value::as_str) == Some("bottom"),
        menu,
        reach_top: s(p, "onReachTop"),
        reach_bottom: s(p, "onReachBottom"),
        chat_log: s(p, "chatLog"),
    }
}

impl<'a> Walker<'a> {
    fn new(hide_conversations: bool, values: &'a Map<String, Value>, expanded: &'a HashSet<String>) -> Self {
        Walker {
            hide_conversations,
            values,
            expanded,
            rows: Vec::new(),
            cards: Vec::new(),
            next_card: 0,
            styles: Vec::new(),
            menu: Vec::new(),
            form: false,
            boxes: Vec::new(),
            box_looks: Vec::new(),
            cur_box: 0,
            pending_sep: false,
            ctx_menu: Vec::new(),
            ctx_group: String::new(),
            hover: false,
        }
    }

    /// A row's open menu or picker, in the floating drop-down.
    fn open_menu(&mut self, n: &Value, path: &str) {
        if n["type"] == "picker" {
            let id = n["id"].as_str().unwrap_or_default().to_owned();
            self.with_menu(|w| w.picker_options(n, 0, &id, 0));
        } else {
            self.with_menu(|w| w.menu_items(n, 0, path, 0));
        }
    }

    /// Runs `f` with its rows going to the floating drop-down instead.
    fn with_menu(&mut self, f: impl FnOnce(&mut Self)) {
        let rows = std::mem::take(&mut self.rows);
        let cards = std::mem::take(&mut self.cards);
        let boxes = std::mem::take(&mut self.boxes);
        let (cur_box, pending_sep) = (std::mem::take(&mut self.cur_box), std::mem::take(&mut self.pending_sep));
        // A drop-down's entries are its own: no right-click menu, always drawn.
        let (ctx_menu, ctx_group, hover) = (std::mem::take(&mut self.ctx_menu), std::mem::take(&mut self.ctx_group), std::mem::take(&mut self.hover));
        f(self);
        let mut entries = std::mem::replace(&mut self.rows, rows);
        self.cards = cards;
        self.boxes = boxes;
        (self.cur_box, self.pending_sep) = (cur_box, pending_sep);
        (self.ctx_menu, self.ctx_group, self.hover) = (ctx_menu, ctx_group, hover);
        self.menu.append(&mut entries);
    }
}

impl Walker<'_> {
    fn finish(self) -> Vec<Row> {
    // Card runs: consecutive rows of one card.
    let w = self;
    let mut rows = w.rows;
    for i in 0..rows.len() {
        let c = w.cards[i];
        if c == 0 {
            continue;
        }
        let before = i > 0 && w.cards[i - 1] == c;
        let after = i + 1 < rows.len() && w.cards[i + 1] == c;
        rows[i].card = match (before, after) {
            (false, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
            (true, false) => 4,
        };
        if let Some(st) = w.styles.get(c as usize - 1) {
            rows[i].card_bg = st.bg.clone();
            rows[i].card_border = st.border;
            rows[i].card_radius = st.radius;
            rows[i].card_pad = st.pad;
            rows[i].card_align = st.align.clone();
        }
    }
    for i in 0..rows.len() {
        let b = w.boxes[i];
        if b == 0 {
            continue;
        }
        let before = i > 0 && w.boxes[i - 1] == b;
        let after = i + 1 < rows.len() && w.boxes[i + 1] == b;
        rows[i].boxed = match (before, after) {
            (false, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
            (true, false) => 4,
        };
        if !before {
            rows[i].sep = false;
        }
        if let Some((style, depth)) = w.box_looks.get(b as usize - 1) {
            rows[i].box_style = style.clone();
            rows[i].box_depth = *depth;
        }
    }
    rows
    }
}

fn props(n: &Value) -> &Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    n["props"].as_object().unwrap_or_else(|| EMPTY.get_or_init(Map::new))
}

/// A reply's list marker ("•", "◦", "1.", "2)") or quote bar ("▎"), and
/// its nesting level (the em spaces before it).
fn list_marker(text: &str) -> Option<(String, usize)> {
    let mark = text.trim_start_matches('\u{2003}');
    let level = (text.len() - mark.len()) / '\u{2003}'.len_utf8();
    let numbered = mark
        .strip_suffix(['.', ')'])
        .is_some_and(|n| (1..=3).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()));
    (matches!(mark, "•" | "◦" | "▪" | "▎") || numbered).then(|| (mark.to_owned(), level))
}

/// Screen Sharing Mode (View menu): what plugins show has its
/// keys, email addresses and home folder hidden.
pub static SCREEN_SHARE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn s(p: &Map<String, Value>, key: &str) -> String {
    let text = p.get(key).and_then(Value::as_str).unwrap_or_default();
    if key == "text" && SCREEN_SHARE.load(std::sync::atomic::Ordering::Relaxed) {
        let home = std::env::var("HOME").ok();
        return korupsi_plugin_sdk::keys::mask_sensitive(text, home.as_deref());
    }
    text.to_owned()
}

fn b(p: &Map<String, Value>, key: &str) -> bool {
    p.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn children(n: &Value) -> &[Value] {
    n["children"].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The most lines and bytes a long text shows before "Show all" (as
/// macOS's TextClip): a pasted log or a tool's output laid out whole made
/// the chat lag.
const CLIP_LINES: usize = 40;
const CLIP_LEN: usize = 4000;

/// The start of `text` when it's longer than `max_lines` (the node's own
/// limit, 0 = none; at most `CLIP_LINES`) or `CLIP_LEN`, and its line count.
fn clip(text: &str, max_lines: u32) -> Option<(String, usize)> {
    let limit = if max_lines == 0 { CLIP_LINES } else { (max_lines as usize).min(CLIP_LINES) };
    let newlines = text.bytes().filter(|&b| b == b'\n').count();
    if text.len() <= CLIP_LEN && newlines < limit {
        return None;
    }
    let lines = if text.ends_with('\n') { newlines } else { newlines + 1 };
    let mut end = text.match_indices('\n').nth(limit - 1).map_or(text.len(), |(i, _)| i);
    end = end.min(CLIP_LEN);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some((text[..end].trim_end_matches('\n').to_owned(), lines))
}

/// `text` in pieces of `CLIP_LINES` lines, at most `CLIP_LEN` bytes each
/// (a long line is split too, at a character).
fn chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text.trim_end_matches('\n');
    while !rest.is_empty() {
        let mut end = rest.match_indices('\n').nth(CLIP_LINES - 1).map_or(rest.len(), |(i, _)| i).min(CLIP_LEN);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        out.push(&rest[..end]);
        rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
    }
    if out.is_empty() {
        out.push("");
    }
    out
}

fn max_lines(p: &Map<String, Value>) -> u32 {
    p.get("maxLines").and_then(Value::as_u64).unwrap_or(0) as u32
}

impl Walker<'_> {
    fn push(&mut self, mut row: Row, card: u32) {
        if self.cur_box != 0 && std::mem::take(&mut self.pending_sep) {
            row.sep = true;
        }
        if row.menu.is_empty() && !self.ctx_menu.is_empty() {
            row.menu = self.ctx_menu.clone();
            row.group = self.ctx_group.clone();
        }
        // Open in ▸ is the app's to fill: out of the plain entries.
        if let Some(i) = row.menu.iter().position(|m| m.action.starts_with(HOST_OPEN_IN)) {
            row.open_in = row.menu.remove(i).action[HOST_OPEN_IN.len()..].to_owned();
        }
        row.hover_only |= self.hover;
        self.rows.push(row);
        self.cards.push(card);
        self.boxes.push(self.cur_box);
    }

    /// A text (or code) row, cut to its first lines with "Show all N
    /// lines" under it while long; `key` remembers it opened. Opened, it
    /// goes in rows of `CLIP_LINES` lines (style "chunk-first", "-middle",
    /// "-last"), so the chat list builds only those on screen: one row of
    /// 10,000 lines was laid out whole on every scroll.
    fn push_long(&mut self, mut row: Row, max_lines: u32, key: &str, card: u32) {
        let key = format!("{key}~all");
        let Some((preview, lines)) = clip(&row.text, max_lines) else {
            self.push(row, card);
            return;
        };
        let depth = row.depth;
        let open = self.expanded.contains(&key);
        if open {
            let full = std::mem::take(&mut row.text);
            let chunks = chunks(&full);
            let last = chunks.len() - 1;
            for (i, chunk) in chunks.into_iter().enumerate() {
                let style = match i {
                    0 if last == 0 => row.style.clone(),
                    0 => "chunk-first".into(),
                    i if i == last => "chunk-last".into(),
                    _ => "chunk-middle".into(),
                };
                let label = if i == 0 { row.label.clone() } else { String::new() };
                self.push(Row { text: chunk.to_owned(), style, label, copy: full.clone(), ..row.clone() }, card);
            }
        } else {
            row.copy = std::mem::replace(&mut row.text, preview);
            self.push(row, card);
        }
        let text = if open { "Show less".to_owned() } else { format!("Show all {lines} lines") };
        let button = Item { kind: ItemKind::Button, text, action: format!("{TOGGLE}{key}"), font: "caption".into(), fg: "accent".into(), ..Item::default() };
        self.push(Row { kind: RowKind::Row, depth, items: vec![button], ..Row::default() }, card);
    }

    /// A `copyable` text's Copy (the app puts its whole text on the
    /// clipboard), under it, shown while the pointer is over it.
    fn copy_button(&mut self, p: &Map<String, Value>, depth: usize, card: u32) {
        if !b(p, "copyable") {
            return;
        }
        let button = Item { kind: ItemKind::Button, text: "Copy".into(), icon: "doc.on.doc".into(), action: format!("{COPY}{}", s(p, "text")), font: "caption".into(), style: "borderless".into(), ..Item::default() };
        let spacer = Item { kind: ItemKind::Spacer, ..Item::default() };
        self.push(Row { kind: RowKind::Row, depth, items: vec![spacer, button], hover_only: true, ..Row::default() }, card);
    }

    /// A picker's chosen value: none of its options yet (the plugin
    /// didn't say) is its first, the one the plugin shows by default.
    fn picked(&self, id: &str, p: &Map<String, Value>) -> String {
        let value = self.value_of(id, p);
        let options: Vec<&str> = p.get("options").and_then(Value::as_array).into_iter().flatten().filter_map(|o| o["value"].as_str()).collect();
        if options.contains(&value.as_str()) {
            return value;
        }
        options.first().map_or(value, |v| v.to_string())
    }

    fn value_of(&self, id: &str, p: &Map<String, Value>) -> String {
        let v = self.values.get(id).or_else(|| p.get("value"));
        match v {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(b)) => b.to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }

    /// `node` and what it holds, as rows. `path` names it for open/closed.
    /// A node's right-click menu and `hoverOnly` go to every row it makes.
    fn node(&mut self, n: &Value, depth: usize, path: &str, card: u32) {
        let p = props(n);
        let mut menu = context_menu(p);
        // A horizontal stack is one row: a menu on one of its items (a
        // step's title) is the row's.
        if menu.is_empty() && n["type"] == "hstack" {
            menu = children(n).iter().map(|c| context_menu(props(c))).find(|m| !m.is_empty()).unwrap_or_default();
        }
        let outer = (!menu.is_empty()).then(|| (std::mem::replace(&mut self.ctx_menu, menu), std::mem::replace(&mut self.ctx_group, path.to_owned())));
        let hover = self.hover;
        self.hover |= b(p, "hoverOnly");
        self.node_rows(n, depth, path, card);
        self.hover = hover;
        if let Some((menu, group)) = outer {
            (self.ctx_menu, self.ctx_group) = (menu, group);
        }
    }

    fn node_rows(&mut self, n: &Value, depth: usize, path: &str, card: u32) {
        let p = props(n);
        // Vibe: the chat list on the left already holds the conversations,
        // so their tab strip is left out (as the macOS Vibe window). The
        // plugin's toolbar stays (marked `windowHidden`: this window has no
        // toolbar of its own drawn from `_toolbar` yet).
        if self.hide_conversations && n["id"] == "tab-strip" {
            return;
        }
        // A box: its rows form one card (unless already inside one).
        let card = if card == 0 && (p.get("background").is_some() || b(p, "bordered")) {
            self.next_card += 1;
            let f = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
            self.styles.push(CardStyle { bg: s(p, "background"), border: b(p, "bordered"), radius: f("cornerRadius"), pad: f("padding"), align: s(p, "align") });
            self.next_card
        } else {
            card
        };
        let base = |kind| Row {
            kind,
            depth,
            font: s(p, "font"),
            fg: s(p, "foreground"),
            align: s(p, "align"),
            dot: s(p, "dot"),
            pulse: b(p, "pulse"),
            disabled: b(p, "disabled"),
            ..Row::default()
        };
        let id = n["id"].as_str().unwrap_or_default();
        match n["type"].as_str().unwrap_or_default() {
            "vstack" | "scroll" | "list" | "form" | "timeline" => {
                let in_form = self.form || n["type"] == "form";
                let form = std::mem::replace(&mut self.form, in_form);
                for (i, c) in children(n).iter().enumerate() {
                    self.node(c, depth, &format!("{path}.{i}"), card);
                }
                self.form = form;
            }
            // In a card already (an accordion's): a box of its own, its
            // children parted by lines, as the web mockup's `.box`.
            "section" if card != 0 && self.cur_box == 0 => {
                let title = s(p, "title");
                if !title.is_empty() {
                    self.push(Row { text: title, sub: s(p, "subtitle"), ..base(RowKind::Heading) }, card);
                }
                self.box_looks.push((if s(p, "style") == "destructive" { "danger".into() } else { String::new() }, depth));
                self.cur_box = self.box_looks.len() as u32;
                for (i, c) in children(n).iter().enumerate() {
                    let before = self.rows.len();
                    self.node(c, depth, &format!("{path}.{i}"), card);
                    // The next child that shows rows starts past a line.
                    if self.rows.len() > before {
                        self.pending_sep = true;
                    }
                }
                self.cur_box = 0;
                self.pending_sep = false;
                let footer = s(p, "footer");
                if !footer.is_empty() {
                    self.push(Row { text: footer, fg: "secondary".into(), font: "caption".into(), ..base(RowKind::Text) }, card);
                }
            }
            "section" => {
                let title = s(p, "title");
                if !title.is_empty() {
                    self.push(Row { text: title, sub: s(p, "subtitle"), ..base(RowKind::Heading) }, card);
                }
                // Its rows in one box, as a grouped macOS form: the title
                // above it and the footer under it stay outside.
                let inner = if card == 0 {
                    self.next_card += 1;
                    self.styles.push(CardStyle { bg: "fill".into(), border: true, radius: 10.0, pad: 10.0, align: String::new() });
                    self.next_card
                } else {
                    card
                };
                for (i, c) in children(n).iter().enumerate() {
                    self.node(c, depth, &format!("{path}.{i}"), inner);
                }
                let footer = s(p, "footer");
                if !footer.is_empty() {
                    self.push(Row { text: footer, fg: "secondary".into(), font: "caption".into(), ..base(RowKind::Text) }, card);
                }
            }
            "disclosure" | "menu" => {
                let style = s(p, "style");
                let on_change = s(p, "onChange");
                let is_accordion = n["type"] == "disclosure" && style == "accordion";
                let open = if is_accordion && !on_change.is_empty() {
                    b(p, "expanded")
                } else {
                    self.expanded.contains(path) || (n["type"] == "disclosure" && b(p, "expanded") && !self.expanded.contains(&format!("!{path}")))
                };
                let title = if n["type"] == "menu" { menu_title(p) } else { s(p, "title") };
                let action = if is_accordion && !on_change.is_empty() { on_change } else { format!("{TOGGLE}{path}") };
                self.push(
                    Row {
                        text: title,
                        sub: s(p, "subtitle"),
                        icon: s(p, "systemImage"),
                        style,
                        action,
                        checked: open,
                        ..base(RowKind::Toggle)
                    },
                    card,
                );
                if open && n["type"] == "menu" {
                    self.with_menu(|w| w.menu_items(n, 0, path, 0));
                } else if open {
                    // An accordion's content starts under its title (past
                    // its icon), its `footer` a description first.
                    let child_depth = if is_accordion { depth + 3 } else { depth + 1 };
                    let desc = s(p, "footer");
                    if is_accordion && !desc.is_empty() {
                        self.push(Row { text: desc, fg: "secondary".into(), font: "caption".into(), depth: child_depth, ..Row::default() }, card);
                    }
                    self.menu_items(n, child_depth, path, card);
                }
            }
            "hstack" if children(n).iter().any(|c| c["type"] == "image" && props(c).contains_key("path")) => {
                // A row of pictures (a message's attached images); any
                // icons beside them are left out.
                let pictures: Vec<&Value> = children(n).iter().filter(|c| c["type"] == "image" && props(c).contains_key("path")).collect();
                let size = |k: &str, or: f64| pictures.iter().filter_map(|c| props(c).get(k).and_then(Value::as_f64)).reduce(f64::max).unwrap_or(or) as f32;
                let (w, h) = (size("width", 240.0), size("height", 180.0));
                self.push(Row { images: pictures.iter().map(|c| s(props(c), "path")).collect(), image_w: w, image_h: h, ..base(RowKind::Image) }, card);
            }
            "hstack" => {
                let mut items = Vec::new();
                let mut open_menus = Vec::new();
                self.items(n, path, &mut items, &mut open_menus);
                // Under a form's fields (a picker's picks, its hint): an
                // empty label column first, so it starts where they do.
                if self.form && card != 0 && (b(p, "formIndent") || p.contains_key("formLabel")) {
                    items.insert(0, Item { text: s(p, "formLabel"), value: s(p, "formHint"), style: "form-label".into(), ..Item::default() });
                }
                // A form's field with a button beside it ("Browse…"): its
                // label in the form's label column, as a lone field's.
                if self.form && card != 0 && items.first().is_some_and(|i| i.kind == ItemKind::TextField) {
                    let label = std::mem::take(&mut items[0].text);
                    items.insert(0, Item { text: label, style: "form-label".into(), ..Item::default() });
                }
                // A row of one text is just that text (keeps wrapping).
                if let [only] = items.as_slice() {
                    if only.kind == ItemKind::Text && only.style.is_empty() {
                        self.push_long(Row { text: only.text.clone(), markdown: only.markdown, font: only.font.clone(), fg: only.fg.clone(), ..base(RowKind::Text) }, only.max_lines, path, card);
                        return;
                    }
                }
                // A list item or a quote of a reply (the SDK's `rich_text`:
                // "•", "◦", "1." or "▎", em spaces before it per nesting
                // level, then the text): the marker hangs in its column,
                // the text wraps beside it, nested items step in.
                if let [marker, body] = items.as_slice() {
                    if let Some((mark, level)) = list_marker(&marker.text).filter(|_| marker.kind == ItemKind::Text && body.kind == ItemKind::Text && marker.style.is_empty() && body.style.is_empty()) {
                        let row = base(RowKind::Text);
                        self.push_long(
                            Row {
                                label: mark,
                                style: "list".into(),
                                depth: row.depth + level,
                                text: body.text.clone(),
                                markdown: body.markdown,
                                font: body.font.clone(),
                                fg: body.fg.clone(),
                                ..row
                            },
                            body.max_lines,
                            path,
                            card,
                        );
                        return;
                    }
                }
                // A label and a text ("IN" + the command): the label in a
                // left column, the text wrapping beside it (as macOS).
                if let [label, body] = items.as_slice() {
                    if label.kind == ItemKind::Text && body.kind == ItemKind::Text && label.style.is_empty() && body.style.is_empty() && label.text.chars().count() <= 6 && !label.text.contains('\n') {
                        self.push_long(Row { label: label.text.clone(), text: body.text.clone(), markdown: body.markdown, font: body.font.clone(), fg: body.fg.clone(), ..base(RowKind::Text) }, body.max_lines, path, card);
                        return;
                    }
                }
                // One-line texts (`maxLines` 1) stay in the row, cut with "…".
                let items: Vec<Item> = items
                    .into_iter()
                    .map(|mut i| {
                        if i.max_lines == 1 {
                            i.text = i.text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
                        }
                        i
                    })
                    .collect();
                // Other long or multi-line text can't share a row of
                // fixed-height items: it follows as its own wrapping row.
                let (long, items): (Vec<Item>, Vec<Item>) = items
                    .into_iter()
                    .partition(|i| i.kind == ItemKind::Text && i.style != "two-line" && i.max_lines != 1 && (i.text.contains('\n') || i.text.chars().count() > 60));
                if items.iter().any(|i| i.kind != ItemKind::Spacer) {
                    self.push(Row { items, scroll_x: b(p, "scrollX"), ..base(RowKind::Row) }, card);
                }
                for (i, t) in long.into_iter().enumerate() {
                    self.push_long(Row { text: t.text, markdown: t.markdown, font: t.font, fg: t.fg, ..base(RowKind::Text) }, t.max_lines, &format!("{path}~{i}"), card);
                }
                for (menu, menu_path) in open_menus {
                    self.open_menu(menu, &menu_path);
                }
            }
            // A pill on its own row: a status banner (the web mockup's
            // `.status`), tinted its `foreground`.
            "text" | "label" if b(p, "pill") => self.push(Row { text: s(p, "text"), icon: s(p, "systemImage"), style: "banner".into(), ..base(RowKind::Text) }, card),
            "text" | "label" => {
                self.push_long(Row { text: s(p, "text"), icon: s(p, "systemImage"), ..base(RowKind::Text) }, max_lines(p), path, card);
                self.copy_button(p, depth, card);
            }
            "markdown" => {
                self.push_long(Row { text: s(p, "text"), markdown: true, ..base(RowKind::Text) }, max_lines(p), path, card);
                self.copy_button(p, depth, card);
            }
            "code" => self.push_long(Row { text: s(p, "text"), ..base(RowKind::Code) }, max_lines(p), path, card),
            "divider" if self.cur_box != 0 => self.pending_sep = true,
            "divider" => self.push(base(RowKind::Divider), card),
            "image" if p.contains_key("path") => {
                let size = |k: &str, or: f64| p.get(k).and_then(Value::as_f64).unwrap_or(or) as f32;
                self.push(Row { images: vec![s(p, "path")], image_w: size("width", 240.0), image_h: size("height", 180.0), ..base(RowKind::Image) }, card);
            }
            "time" => self.push(Row { text: time_text(p), ..base(RowKind::Text) }, card),
            "spacer" | "image" => {}
            "button" => self.push(Row { text: s(p, "text"), action: s(p, "action"), style: s(p, "style"), checked: b(p, "checked"), ..base(RowKind::Button) }, card),
            "textfield" => {
                let (label, placeholder) = if self.form && card != 0 { (s(p, "placeholder"), String::new()) } else { (String::new(), s(p, "placeholder")) };
                let lines = p.get("lines").and_then(Value::as_u64).unwrap_or(1) as u32;
                // In a form, `footer` is a hint under its label.
                let sub = if label.is_empty() { String::new() } else { s(p, "footer") };
                self.push(Row { id: id.into(), value: self.value_of(id, p), label, placeholder, sub, action: s(p, "onSubmit"), lines, secure: b(p, "secure"), ..base(RowKind::TextField) }, card)
            }
            "composer" => {
                let mut items = Vec::new();
                let mut open_menus = Vec::new();
                self.items(n, path, &mut items, &mut open_menus);
                self.push(
                    Row {
                        id: id.into(),
                        value: self.value_of(id, p),
                        placeholder: s(p, "placeholder"),
                        action: s(p, "onSubmit"),
                        busy: b(p, "busy"),
                        stop_action: s(p, "stopAction"),
                        dictation: b(p, "dictation") && (crate::dictation::SUPPORTED || !s(p, "dictationRecord").is_empty()),
                        dictation_record: s(p, "dictationRecord"),
                        queue: b(p, "queueWhileBusy"),
                        images: p.get("images").and_then(Value::as_array).into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect(),
                        attach_image: Some(s(p, "onAttachImage")).filter(|a| !a.is_empty()).unwrap_or_else(|| "attach_image".into()),
                        attach_file: s(p, "onAttachFile"),
                        paste_keys: s(p, "onPasteKeys"),
                        trigger: s(p, "trigger"),
                        commands: p
                            .get("completions")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_object)
                            .map(|c| (s(c, "name"), s(c, "detail"), s(c, "hint")))
                            .filter(|c| !c.0.is_empty())
                            .collect(),
                        file_mentions: b(p, "fileMentions"),
                        mentions: p
                            .get("mentions")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_object)
                            .map(|c| (s(c, "trigger"), s(c, "name"), s(c, "detail")))
                            .filter(|c| !c.0.is_empty() && !c.1.is_empty())
                            .collect(),
                        mentions_ignored: p.get("mentionsRespectGitIgnore") == Some(&Value::Bool(false)),
                        mention_expand: p
                            .get("mentionExpand")
                            .and_then(Value::as_object)
                            .map(|m| (s(m, "trigger"), s(m, "action")))
                            .filter(|(t, a)| !t.is_empty() && !a.is_empty()),
                        send_cmd_return: b(p, "sendWithCommandReturn"),
                        keep_scroll: p.get("scrollOnSend") == Some(&Value::Bool(false)),
                        empty_return: s(p, "emptyReturn"),
                        empty_escape: s(p, "emptyEscape"),
                        suggestion: s(p, "suggestion"),
                        history: p.get("history").and_then(Value::as_array).into_iter().flatten().filter_map(|h| h.as_str().map(str::to_owned)).collect(),
                        submit_next: s(p, "onSubmitAndNext"),
                        edit_last: s(p, "onEditLast"),
                        editor_context: b(p, "editorContext"),
                        context_no_file: p.get("contextFile") == Some(&Value::Bool(false)),
                        context_no_selection: p.get("contextSelection") == Some(&Value::Bool(false)),
                        items,
                        ..base(RowKind::Composer)
                    },
                    card,
                );
                for (menu, menu_path) in open_menus {
                    self.open_menu(menu, &menu_path);
                }
            }
            // Option cards: its label, then its options as cards, `columns`
            // to a row (3 by default), each with a subtitle, icon and dot.
            "picker" if s(p, "pickerStyle") == "cards" => {
                let value = self.picked(id, p);
                let label = s(p, "text");
                // In a form its label (and `footer`, a hint under it) takes
                // the label column, beside the first row of cards.
                let in_form = self.form && card != 0 && !label.is_empty();
                if !label.is_empty() && !in_form {
                    self.push(Row { items: vec![Item { text: label.clone(), style: "field-label".into(), grow: true, ..Item::default() }], ..base(RowKind::Row) }, card);
                }
                let columns = p.get("columns").and_then(Value::as_u64).unwrap_or(3).max(1) as usize;
                let cards: Vec<Item> = p
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|o| {
                        let v = o["value"].as_str().unwrap_or_default();
                        let str_of = |k: &str| o[k].as_str().unwrap_or_default().to_owned();
                        Item {
                            kind: ItemKind::Button,
                            text: o["label"].as_str().unwrap_or(v).to_owned(),
                            value: str_of("subtitle"),
                            icon: str_of("icon"),
                            fg: str_of("dot"),
                            style: "card".into(),
                            grow: true,
                            checked: v == value,
                            action: format!("{PICK}{id}\u{0}{v}\u{0}{}", s(p, "onChange")),
                            ..Item::default()
                        }
                    })
                    .collect();
                for (i, chunk) in cards.chunks(columns).enumerate() {
                    let mut items = chunk.to_vec();
                    if in_form {
                        let (text, value) = if i == 0 { (label.clone(), s(p, "footer")) } else { Default::default() };
                        items.insert(0, Item { text, value, style: "form-label".into(), ..Item::default() });
                    }
                    // A short last row keeps its cards the width of the others.
                    while items.len() < columns + usize::from(in_form) {
                        items.push(Item { kind: ItemKind::Spacer, style: "card-gap".into(), grow: true, ..Item::default() });
                    }
                    self.push(Row { items, ..base(RowKind::Row) }, card);
                }
                if !in_form && !s(p, "footer").is_empty() {
                    self.push(Row { text: s(p, "footer"), fg: "secondary".into(), font: "caption".into(), ..base(RowKind::Text) }, card);
                }
            }
            "toggle" | "picker" => {
                let mut items = Vec::new();
                self.item(n, path, &mut items, &mut Vec::new());
                // A switch on its own row: the label at the left, the
                // switch at the right edge, as a macOS form's.
                if let [t] = items.as_mut_slice() {
                    if t.kind == ItemKind::Toggle && t.style == "switch" {
                        t.grow = true;
                    }
                }
                // A labelled pop-up on its own row: the label takes the
                // room, the button sits at the right edge.
                // In a form the label keeps its column and the pop-up fills
                // the rest, as the form's fields do.
                if let [label, popup] = items.as_mut_slice() {
                    if popup.kind == ItemKind::Menu && label.style == "form-label" {
                        popup.grow = true;
                    } else if popup.kind == ItemKind::Menu {
                        label.grow = true;
                    }
                }
                self.push(Row { items, ..base(RowKind::Row) }, card);
                if n["type"] == "picker" && self.expanded.contains(path) {
                    self.with_menu(|w| w.picker_options(n, 0, id, 0));
                }
            }
            "empty" => self.push(Row { text: s(p, "text"), sub: s(p, "description"), ..base(RowKind::Empty) }, card),
            "progress" | "activity" => {
                let text = if n["type"] == "activity" { s(p, "text") } else { String::new() };
                // With a value it is a bar (0…1), not a spinner.
                let value = p.get("value").and_then(Value::as_f64).map(|f| f.clamp(0.0, 1.0).to_string()).unwrap_or_default();
                self.push(Row { text, sub: s(p, "subtitle"), value, ..base(RowKind::Activity) }, card)
            }
            "table" => {
                let header: Vec<String> = p.get("header").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
                let cells = |cols: Vec<String>, head: bool| Row {
                    items: cols.into_iter().map(|c| Item { text: c, font: if head { "headline".into() } else { String::new() }, ..Item::default() }).collect(),
                    ..base(RowKind::Table)
                };
                self.next_card += 1;
                self.styles.push(CardStyle { bg: String::new(), border: true, radius: 8.0, pad: 0.0, align: String::new() });
                let table = self.next_card;
                self.push(cells(header, true), table);
                for r in p.get("rows").and_then(Value::as_array).into_iter().flatten() {
                    let cols = r.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
                    self.push(cells(cols, false), table);
                }
            }
            // Unknown: its text if it has one, then its children.
            _ => {
                if p.contains_key("text") {
                    self.push_long(Row { text: s(p, "text"), ..base(RowKind::Text) }, max_lines(p), path, card);
                }
                for (i, c) in children(n).iter().enumerate() {
                    self.node(c, depth, &format!("{path}.{i}"), card);
                }
            }
        }
    }

    /// The children of a horizontal container as inline items. Without a
    /// spacer, the last text takes the room left (and wraps there).
    fn items<'v>(&self, n: &'v Value, path: &str, out: &mut Vec<Item>, open_menus: &mut Vec<(&'v Value, String)>) {
        let start = out.len();
        for (i, c) in children(n).iter().enumerate() {
            self.item(c, &format!("{path}.{i}"), out, open_menus);
        }
        let mine = &mut out[start..];
        if !mine.iter().any(|i| i.kind == ItemKind::Spacer) {
            if let Some(last) = mine.iter_mut().rev().find(|i| i.kind == ItemKind::Text) {
                last.grow = true;
            }
        }
    }

    fn item<'v>(&self, c: &'v Value, path: &str, out: &mut Vec<Item>, open_menus: &mut Vec<(&'v Value, String)>) {
        let p = props(c);
        let base = || Item {
            font: s(p, "font"),
            fg: s(p, "foreground"),
            style: s(p, "style"),
            disabled: b(p, "disabled"),
            checked: b(p, "checked"),
            max_lines: max_lines(p),
            ..Item::default()
        };
        let id = c["id"].as_str().unwrap_or_default();
        match c["type"].as_str().unwrap_or_default() {
            "text" | "label" | "markdown" | "time" | "image" => {
                let text = if c["type"] == "time" { time_text(p) } else { s(p, "text") };
                let icon = s(p, "systemImage");
                let sub = s(p, "subtitle");
                // An avatar (its initial on its color), a pill (a status chip),
                // or a two-line inline title + subtitle.
                if !sub.is_empty() && !b(p, "pill") && !p.contains_key("avatar") {
                    out.push(Item { text, value: sub, icon, style: "two-line".into(), grow: true, ..base() });
                } else {
                    let (style, fg) = if p.contains_key("avatar") {
                        ("avatar".to_owned(), s(p, "avatar"))
                    } else if b(p, "pill") {
                        ("pill".to_owned(), s(p, "foreground"))
                    } else {
                        (s(p, "style"), s(p, "foreground"))
                    };
                    if !text.is_empty() || has_icon(&icon) {
                        out.push(Item { text, icon, markdown: c["type"] == "markdown", style, fg, ..base() });
                    }
                }
            }
            "button" => {
                let icon = s(p, "systemImage");
                let mut text = s(p, "text");
                if b(p, "iconOnly") && has_icon(&icon) {
                    text.clear();
                } else if text.is_empty() && !has_icon(&icon) {
                    text = icon_text(&icon, &s(p, "help"));
                }
                // In a form a plain button is bordered, as the web mockup's.
                let style = match s(p, "style") {
                    st if st.is_empty() && self.form => "bordered".into(),
                    st => st,
                };
                out.push(Item { kind: ItemKind::Button, text, icon, action: s(p, "action"), style, ..base() });
            }
            "menu" if self.hide_conversations && s(p, "systemImage") == CONVERSATIONS_ICON => {}
            "menu" => {
                let icon = s(p, "systemImage");
                let text = if s(p, "text").is_empty() && has_icon(&icon) { "▾".to_owned() } else { menu_title(p) };
                out.push(Item { kind: ItemKind::Menu, text, icon, action: format!("{TOGGLE}{path}"), checked: self.expanded.contains(path), shortcut: s(p, "shortcut"), ..base() });
                if self.expanded.contains(path) {
                    open_menus.push((c, path.to_owned()));
                }
            }
            "spacer" => out.push(Item { kind: ItemKind::Spacer, ..base() }),
            "divider" => {}
            // A switch (the default, as macOS's), a checkbox or a chip.
            // Clicked, the app appends "1" or "0" to `action` (see FLIP).
            "toggle" => out.push(Item {
                kind: ItemKind::Toggle,
                text: s(p, "text"),
                id: id.into(),
                checked: self.values.get(id).or_else(|| p.get("value")).and_then(Value::as_bool).unwrap_or(false),
                style: match s(p, "toggleStyle").as_str() {
                    "checkbox" => "checkbox".into(),
                    "chip" => "chip".into(),
                    _ => "switch".into(),
                },
                action: format!("{FLIP}{id}\u{0}{}\u{0}", s(p, "onChange")),
                ..base()
            }),
            // Segmented (the Settings and Customize sections): every
            // option at once, the chosen one lit, as the macOS app's.
            // Segmented (the Settings and Customize sections): every
            // option at once, the chosen one lit, as the macOS app's. Tabs
            // (underlined) and color swatches (`value` a hex color) too.
            "picker" if matches!(s(p, "pickerStyle").as_str(), "segmented" | "tabs" | "swatches") => {
                let value = self.picked(id, p);
                let kind = s(p, "pickerStyle");
                let label = s(p, "text");
                let form_label = !label.is_empty() && kind != "tabs" && self.form;
                if !label.is_empty() && kind != "tabs" {
                    let hint = if self.form { s(p, "footer") } else { String::new() };
                    out.push(Item { text: label, value: hint, style: if self.form { "form-label" } else { "field-label" }.into(), ..base() });
                }
                let options = p.get("options").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                for (i, o) in options.iter().enumerate() {
                    let v = o["value"].as_str().unwrap_or_default();
                    // Segments are one track: its ends are rounded.
                    let segment = match (i == 0, i + 1 == options.len()) {
                        (true, true) => "segment-only",
                        (true, false) => "segment-first",
                        (false, true) => "segment-last",
                        _ => "segment",
                    };
                    out.push(Item {
                        kind: ItemKind::Button,
                        text: if kind == "swatches" { String::new() } else { o["label"].as_str().unwrap_or(v).to_owned() },
                        icon: s(o.as_object().unwrap_or(p), "icon"),
                        value: o["subtitle"].as_str().unwrap_or_default().to_owned(),
                        action: format!("{PICK}{id}\u{0}{v}\u{0}{}", s(p, "onChange")),
                        style: match kind.as_str() {
                            "tabs" => "tab".into(),
                            "swatches" => "swatch".into(),
                            _ => segment.into(),
                        },
                        fg: if kind == "swatches" { v.to_owned() } else { String::new() },
                        checked: v == value,
                        ..base()
                    });
                }
                // Tabs keep to the left, as a tab bar; so does a form's
                // segmented control, beside its label.
                if kind == "tabs" || form_label {
                    out.push(Item { kind: ItemKind::Spacer, ..Item::default() });
                }
            }
            "picker" => {
                let value = self.picked(id, p);
                let shown = p
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|o| o["value"].as_str() == Some(value.as_str()))
                    .and_then(|o| o["label"].as_str())
                    .unwrap_or(&value)
                    .to_owned();
                // As a macOS form's pop-up: its label, then a button with
                // the chosen option and a chevron (style "popup").
                // In a form: its label (and `footer` hint) in the label column.
                let label = s(p, "text");
                if !label.is_empty() && self.form {
                    out.push(Item { text: label, value: s(p, "footer"), style: "form-label".into(), ..base() });
                } else if !label.is_empty() {
                    out.push(Item { text: label, max_lines: 1, style: "field-label".into(), ..base() });
                }
                out.push(Item { kind: ItemKind::Menu, text: shown, style: "popup".into(), action: format!("{TOGGLE}{path}"), checked: self.expanded.contains(path), ..base() });
                // Open: its options drop down under the row, as a menu's do.
                if self.expanded.contains(path) {
                    open_menus.push((c, path.to_owned()));
                }
            }
            // A progress with a value (the context ring) is a reading, not
            // work under way: show its share instead of a spinner.
            "progress" if p.get("value").and_then(Value::as_f64).is_some() => {
                let pct = format!("{:.0}%", p["value"].as_f64().unwrap_or_default().clamp(0.0, 1.0) * 100.0);
                let action = s(p, "action");
                let kind = if action.is_empty() { ItemKind::Text } else { ItemKind::Button };
                out.push(Item { kind, text: pct, action, font: "caption".into(), style: String::new(), ..base() });
            }
            "progress" | "activity" => out.push(Item { kind: ItemKind::Activity, text: s(p, "text"), ..base() }),
            // A field takes the row's room left: a "Browse…" beside it keeps its size.
            "textfield" => out.push(Item { kind: ItemKind::TextField, id: id.into(), value: self.value_of(id, p), text: s(p, "placeholder"), action: s(p, "onSubmit"), grow: true, secure: b(p, "secure"), ..base() }),
            // A figure (`stat`): its first label above, the rest as its value.
            _ if b(p, "stat") => {
                let kids = children(c);
                let head = kids.first().map(props);
                let mut rest = Vec::new();
                for k in kids.iter().skip(1) {
                    collect_text(k, &mut rest);
                }
                out.push(Item {
                    text: head.map(|h| s(h, "text")).unwrap_or_default(),
                    icon: head.map(|h| s(h, "systemImage")).unwrap_or_default(),
                    value: rest.join(" "),
                    style: "stat".into(),
                    grow: true,
                    ..base()
                });
            }
            // A stack inside a row: its texts, one per line.
            _ => {
                let mut lines = Vec::new();
                collect_text(c, &mut lines);
                if !lines.is_empty() {
                    out.push(Item { text: lines.join("\n"), ..base() });
                }
            }
        }
    }

    /// An open menu's (or disclosure's) entries, as rows under it.
    fn menu_items(&mut self, n: &Value, depth: usize, path: &str, card: u32) {
        if n["type"] == "menu" {
            self.menu_entries(n, depth, path, card);
        } else {
            for (i, c) in children(n).iter().enumerate() {
                self.node(c, depth, &format!("{path}.{i}"), card);
            }
        }
    }

    /// A menu's (or its section's) entries, as menu rows.
    fn menu_entries(&mut self, n: &Value, depth: usize, path: &str, card: u32) {
        {
            for (i, c) in children(n).iter().enumerate() {
                let p = props(c);
                match c["type"].as_str().unwrap_or_default() {
                    "button" => self.push(
                        Row {
                            kind: RowKind::Button,
                            depth,
                            text: s(p, "text"),
                            action: s(p, "action"),
                            style: "menu".into(),
                            checked: b(p, "checked"),
                            disabled: b(p, "disabled"),
                            ..Row::default()
                        },
                        card,
                    ),
                    "divider" => self.push(Row { kind: RowKind::Divider, depth, ..Row::default() }, card),
                    // A menu in a menu: one row ("Gemini 4 Neon  Medium ›")
                    // whose entries fly out beside the menu (style
                    // "flyout"), one open at a time.
                    "menu" => {
                        let key = format!("{SUBMENU}{path}.{i}");
                        let open = self.expanded.contains(&key);
                        self.push(
                            Row {
                                kind: RowKind::Button,
                                depth,
                                text: s(p, "text"),
                                value: s(p, "subtitle"),
                                action: format!("{TOGGLE}{key}"),
                                style: "submenu".into(),
                                checked: open,
                                disabled: b(p, "disabled"),
                                ..Row::default()
                            },
                            card,
                        );
                        if open {
                            let start = self.rows.len();
                            self.menu_entries(c, 0, &format!("{path}.{i}"), 0);
                            for r in &mut self.rows[start..] {
                                r.style = "flyout".into();
                            }
                        }
                    }
                    // A section: its title, then its entries as the menu's.
                    "section" => {
                        let title = s(p, "title");
                        if !title.is_empty() {
                            self.push(Row { kind: RowKind::Heading, depth, text: title, style: "menu".into(), ..Row::default() }, card);
                        }
                        self.menu_entries(c, depth, &format!("{path}.{i}"), card);
                    }
                    _ => self.node(c, depth, &format!("{path}.{i}"), card),
                }
            }
        }
    }

    /// An open picker's options; picking one sets the value.
    fn picker_options(&mut self, n: &Value, depth: usize, id: &str, card: u32) {
        let p = props(n);
        let current = self.value_of(id, p);
        for o in p.get("options").and_then(Value::as_array).into_iter().flatten() {
            let value = o["value"].as_str().unwrap_or_default();
            self.push(
                Row {
                    kind: RowKind::Button,
                    depth,
                    text: o["label"].as_str().unwrap_or(value).to_owned(),
                    action: format!("{PICK}{id}\u{0}{value}\u{0}{}", s(p, "onChange")),
                    style: "menu".into(),
                    checked: value == current,
                    ..Row::default()
                },
                card,
            );
        }
    }
}

/// The open-key prefix of a menu inside a menu: opening one closes its
/// siblings, as a submenu does.
pub const SUBMENU: &str = "\u{203a}";

/// The prefix of a toggle's click: `FLIP id \0 onChange \0` and then "1"
/// (on) or "0" (off), appended by the app.
pub const FLIP: &str = "\u{1}flip:";

/// The prefix of picker choices: `PICK id \0 value \0 onChange`.
pub const PICK: &str = "\u{1}pick:";

/// The conversation menu's icon (Claude Code, Makelar Code): how it's
/// known when the host lists conversations itself.
pub const CONVERSATIONS_ICON: &str = "bubble.left.and.bubble.right";

/// Whether `symbol` has a Lucide look-alike (src/icon_map.rs).
pub fn has_icon(symbol: &str) -> bool {
    !symbol.is_empty() && crate::icon_map::SF_TO_LUCIDE.iter().any(|(sf, _)| *sf == symbol)
}

fn menu_title(p: &Map<String, Value>) -> String {
    let text = s(p, "text");
    if text.is_empty() {
        format!("{} ▾", icon_text(&s(p, "systemImage"), &s(p, "help")))
    } else {
        format!("{text} ▾")
    }
}

/// A button that is only an SF Symbol: a glyph for the common ones, else
/// its tooltip's first word.
fn icon_text(symbol: &str, help: &str) -> String {
    let glyph = match symbol {
        "plus" | "plus.square.on.square" => "+",
        "xmark" | "xmark.circle" => "×",
        "gearshape" | "gear" => "⚙",
        "paperclip" => "📎",
        "arrow.up" | "arrow.up.circle.fill" => "↑",
        "stop.fill" | "stop.circle.fill" => "■",
        "chevron.left" => "‹",
        "chevron.right" => "›",
        "ellipsis" | "ellipsis.circle" => "…",
        "magnifyingglass" => "⌕",
        "doc.on.doc" => "⧉",
        "arrow.clockwise" => "↻",
        "trash" => "🗑",
        "bolt" => "⚡",
        "sparkles" => "✦",
        "square.and.pencil" => "✎",
        _ => "",
    };
    if !glyph.is_empty() {
        return glyph.to_owned();
    }
    help.split([':', '—', ',']).next().unwrap_or_default().trim().to_owned()
}

fn collect_text(n: &Value, out: &mut Vec<String>) {
    let p = props(n);
    if matches!(n["type"].as_str(), Some("text" | "label" | "markdown")) {
        let t = s(p, "text");
        if !t.is_empty() {
            out.push(t);
        }
    }
    for c in children(n) {
        collect_text(c, out);
    }
}

/// A `time` node's text in local time: "Today", "Yesterday" or "Mon 30 Nov"
/// for a `day`, else the time of day ("21:21").
fn time_text(p: &Map<String, Value>) -> String {
    let Some(epoch) = p.get("epoch").and_then(Value::as_f64) else { return String::new() };
    local_time_text(epoch as i64, now_secs(), korupsi_plugin_sdk::sys::utc_offset_secs(), p.get("format").and_then(Value::as_str) == Some("day"))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn local_time_text(epoch: i64, now: i64, offset: i64, day: bool) -> String {
    let local = epoch + offset;
    let days = local.div_euclid(86_400);
    if !day {
        let secs = local.rem_euclid(86_400);
        return format!("{}:{:02}", secs / 3600, secs % 3600 / 60);
    }
    match (now + offset).div_euclid(86_400) - days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => {
            // Civil date from days since 1970 (Howard Hinnant's algorithm).
            let z = days + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
            const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
            format!("{} {d} {}", WEEKDAYS[days.rem_euclid(7) as usize], MONTHS[(m - 1) as usize])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows(tree: Value, open: &[&str]) -> Vec<Row> {
        let expanded = open.iter().map(|s| s.to_string()).collect();
        flatten(&tree, &Map::new(), &expanded)
    }

    #[test]
    fn stacks_become_rows_and_items() {
        let r = rows(
            json!({"type": "vstack", "children": [
                {"type": "text", "props": {"text": "hi", "font": "headline"}},
                {"type": "hstack", "children": [
                    {"type": "text", "props": {"text": "a"}},
                    {"type": "spacer"},
                    {"type": "button", "props": {"text": "Go", "action": "go"}},
                    {"type": "vstack", "children": [{"type": "text", "props": {"text": "x"}}, {"type": "text", "props": {"text": "y"}}]},
                ]},
            ]}),
            &[],
        );
        assert_eq!(r.len(), 3, "{r:#?}");
        assert_eq!((r[0].kind, r[0].text.as_str(), r[0].font.as_str()), (RowKind::Text, "hi", "headline"));
        let kinds: Vec<_> = r[1].items.iter().map(|i| i.kind).collect();
        assert_eq!(kinds, [ItemKind::Text, ItemKind::Spacer, ItemKind::Button]);
        // The stack's lines don't fit a row of controls: they follow it.
        assert_eq!((r[2].kind, r[2].text.as_str()), (RowKind::Text, "x\ny"));
    }

    #[test]
    fn the_composer_stays_at_the_bottom_before_the_chat_list_arrives() {
        let root = json!({"type": "vstack", "children": [
            {"type": "hstack", "children": [{"type": "text", "props": {"text": "Header"}}]},
            {"type": "vstack", "children": [{"type": "text", "props": {"text": "Welcome"}}]},
            {"type": "vstack", "children": [{"type": "composer", "id": "input", "props": {"onSubmit": "send"}}]}
        ]});
        let panes = panes(&root, &Map::new(), &HashSet::new(), false);
        assert!(panes.header.iter().any(|r| r.items.iter().any(|i| i.text == "Header") || r.text == "Header"));
        assert!(panes.body.iter().any(|r| r.text == "Welcome"));
        assert!(!panes.footer.is_empty(), "the composer is the footer");
        assert!(panes.body.iter().all(|r| r.kind != RowKind::Composer));
    }

    #[test]
    fn a_section_boxes_its_rows_but_not_its_title_or_footer() {
        let root = json!({"type": "vstack", "children": [
            {"type": "section", "props": {"title": "Engine", "footer": "A chat keeps its engine."}, "children": [
                {"type": "text", "props": {"text": "New conversations use"}},
                {"type": "text", "props": {"text": "This conversation"}}
            ]}
        ]});
        let rows = flatten(&root, &Map::new(), &HashSet::new());
        let card = |t: &str| rows.iter().find(|r| r.text == t).map(|r| r.card).unwrap();
        assert_eq!(card("Engine"), 0, "the title sits above the box");
        assert!(card("New conversations use") > 0 && card("This conversation") > 0, "both rows in the box");
        assert_eq!(card("A chat keeps its engine."), 0, "the footer sits under it");
    }

    #[test]
    fn a_segmented_picker_shows_every_option() {
        let root = json!({"type": "hstack", "children": [
            {"type": "picker", "id": "section", "props": {"pickerStyle": "segmented", "value": "skills", "onChange": "section", "options": [
                {"value": "plugins", "label": "Plugins"}, {"value": "skills", "label": "Skills"}]}}
        ]});
        let panes = panes(&root, &Map::new(), &HashSet::new(), false);
        let items: Vec<&Item> = panes.body.iter().flat_map(|r| &r.items).collect();
        assert_eq!(items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["Plugins", "Skills"]);
        assert!(items[1].checked && !items[0].checked);
        assert_eq!(items[0].action, format!("{PICK}section\u{0}plugins\u{0}section"));
        // Not said yet: the first is the one shown.
        let mut unset = root.clone();
        unset["children"][0]["props"].as_object_mut().unwrap().remove("value");
        let shown = super::panes(&unset, &Map::new(), &HashSet::new(), false);
        assert!(shown.body[0].items[0].checked);
    }

    #[test]
    fn a_picker_in_a_row_drops_down_its_options() {
        let root = json!({"type": "hstack", "children": [
            {"type": "text", "props": {"text": "New conversations use"}},
            {"type": "picker", "id": "engine", "props": {"value": "claude", "options": [
                {"value": "claude", "label": "Claude Code"}, {"value": "agy", "label": "Antigravity"}]}}
        ]});
        let mut expanded = HashSet::new();
        expanded.insert("0.1".to_owned());
        let panes = panes(&root, &Map::new(), &expanded, false);
        let labels: Vec<String> = panes.menu.iter().flat_map(|r| r.items.iter().map(|i| i.text.clone()).chain(std::iter::once(r.text.clone()))).collect();
        assert!(labels.iter().any(|l| l.contains("Antigravity")), "{labels:?}");
    }

    #[test]
    fn a_menu_in_a_menu_flies_out_beside_it() {
        let tree = json!({"type": "hstack", "children": [{"type": "menu", "props": {"text": "Model"}, "children": [
            {"type": "section", "props": {"title": "Model"}, "children": [
                {"type": "menu", "props": {"text": "Gemini 4 Neon", "subtitle": "Medium"}, "children": [
                    {"type": "section", "props": {"title": "Thinking effort"}, "children": [
                        {"type": "button", "props": {"text": "High", "action": "agy_pick:neon@high"}}]}]},
                {"type": "button", "props": {"text": "GPT-OSS", "action": "agy_pick:gpt"}}]}]}]});
        let key = format!("{SUBMENU}0.0.0.0");
        let closed = panes(&tree, &Map::new(), &["0.0".to_string()].into_iter().collect(), false).menu;
        let row = closed.iter().find(|r| r.text == "Gemini 4 Neon").expect("the model's row");
        assert_eq!((row.style.as_str(), row.value.as_str(), row.action.clone()), ("submenu", "Medium", format!("{TOGGLE}{key}")));
        assert!(closed.iter().all(|r| r.style != "flyout"), "closed: nothing beside it");
        let open = panes(&tree, &Map::new(), &["0.0".to_string(), key].into_iter().collect(), false).menu;
        let flyout: Vec<&Row> = open.iter().filter(|r| r.style == "flyout").collect();
        assert!(flyout.iter().any(|r| r.text == "Thinking effort") && flyout.iter().any(|r| r.action == "agy_pick:neon@high"), "{flyout:?}");
        assert!(open.iter().any(|r| r.text == "GPT-OSS" && r.style == "menu"), "the menu stays");
    }

    #[test]
    fn open_menus_list_their_items_and_boxes_make_cards() {
        let tree = json!({"type": "vstack", "children": [
            {"type": "hstack", "children": [{"type": "menu", "props": {"text": "Model"}, "children": [
                {"type": "button", "props": {"text": "Opus", "action": "m:opus", "checked": true}},
            ]}]},
            {"type": "vstack", "props": {"background": "fill"}, "children": [
                {"type": "text", "props": {"text": "one"}}, {"type": "text", "props": {"text": "two"}},
            ]},
        ]});
        let closed = rows(tree.clone(), &[]);
        assert_eq!(closed[0].items[0].action, format!("{TOGGLE}0.0.0"));
        assert_eq!(closed.len(), 3);
        let open = rows(tree.clone(), &["0.0.0"]);
        // The open menu floats: the rows below stay where they were.
        assert_eq!(open.len(), 3);
        assert_eq!((open[1].card, open[2].card), (2, 4));
        let menu = panes(&tree, &Map::new(), &["0.0.0".to_string()].into_iter().collect(), false).menu;
        assert_eq!((menu[0].text.as_str(), menu[0].action.as_str(), menu[0].checked), ("Opus", "m:opus", true));
    }

    #[test]
    fn a_chat_under_a_toast_still_splits_around_its_scroll() {
        let tree = json!({"type": "vstack", "children": [
            {"type": "hstack", "children": [{"type": "text", "props": {"text": "New thread."}}]},
            {"type": "divider"},
            {"type": "vstack", "children": [
                {"type": "scroll", "props": {"anchor": "bottom"}, "children": [
                    {"type": "text", "props": {"text": "hi", "background": "accent", "align": "trailing", "padding": 10.0}},
                ]},
                {"type": "composer", "id": "input", "props": {"onSubmit": "send"}},
            ]},
        ]});
        let p = panes(&tree, &Map::new(), &HashSet::new(), false);
        assert_eq!((p.body.len(), p.body[0].card_align.as_str()), (1, "trailing"), "the bubble is in the body");
        assert_eq!(p.footer[0].kind, RowKind::Composer);
    }

    #[test]
    fn a_chat_splits_around_its_scroll() {
        let tree = json!({"type": "vstack", "children": [
            {"type": "text", "props": {"text": "head"}},
            {"type": "scroll", "props": {"anchor": "bottom"}, "children": [{"type": "text", "props": {"text": "msg"}}]},
            {"type": "composer", "id": "input", "props": {"onSubmit": "send"}},
        ]});
        let p = panes(&tree, &Map::new(), &HashSet::new(), false);
        assert_eq!((p.header.len(), p.body.len(), p.footer.len()), (1, 1, 1));
        assert!(p.stick_to_bottom);
        assert_eq!((p.footer[0].kind, p.footer[0].id.as_str()), (RowKind::Composer, "input"));
    }

    #[test]
    fn a_label_and_its_text_share_a_row() {
        // "IN" + the command: one row, the label in its left column (macOS).
        let r = rows(
            json!({"type": "hstack", "children": [
                {"type": "text", "props": {"text": "IN", "font": "code"}},
                {"type": "text", "props": {"text": "git diff\n--stat", "font": "code"}},
            ]}),
            &[],
        );
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].kind, r[0].label.as_str(), r[0].text.as_str(), r[0].font.as_str()), (RowKind::Text, "IN", "git diff\n--stat", "code"));
        // A long body is cut at its maxLines, "Show all" under it (macOS).
        let r = rows(
            json!({"type": "hstack", "children": [
                {"type": "text", "props": {"text": "OUT"}},
                {"type": "text", "props": {"text": "1\n2\n3\n4", "maxLines": 2}},
            ]}),
            &[],
        );
        assert_eq!(r[0].text, "1\n2");
        assert_eq!(r[1].items[0].text, "Show all 4 lines");
    }

    #[test]
    fn the_body_says_what_its_ends_ask_for() {
        let tree = json!({"type": "vstack", "children": [
            {"type": "scroll", "props": {"anchor": "bottom", "onReachTop": "chat_older", "onReachBottom": "chat_newer"}, "children": [{"type": "text", "props": {"text": "msg"}}]},
            {"type": "composer", "id": "input"},
        ]});
        let p = panes(&tree, &Map::new(), &HashSet::new(), false);
        assert_eq!((p.reach_top.as_str(), p.reach_bottom.as_str()), ("chat_older", "chat_newer"));
        assert_eq!(list_marker("\u{2003}◦"), Some(("◦".into(), 1)));
        assert_eq!(list_marker("12."), Some(("12.".into(), 0)));
        assert_eq!(list_marker("IN"), None);
        let plain = json!({"type": "vstack", "children": [{"type": "scroll", "children": []}, {"type": "composer", "id": "input"}]});
        assert_eq!(panes(&plain, &Map::new(), &HashSet::new(), false).reach_top, "");
    }

    #[test]
    fn vibe_leaves_out_the_tab_strip() {
        let tree = json!({"type": "vstack", "children": [
            {"type": "hstack", "id": "tab-strip", "children": [{"type": "button", "props": {"text": "Chat", "action": "tab:0"}}]},
            {"type": "text", "props": {"text": "hello"}},
        ]});
        let lock_in = flatten_with_menu(&tree, &Map::new(), &HashSet::new(), false).0;
        let vibe = flatten_with_menu(&tree, &Map::new(), &HashSet::new(), true).0;
        assert_eq!((lock_in.len(), vibe.len()), (2, 1));
        assert_eq!(vibe[0].text, "hello");
    }

    #[test]
    fn a_one_line_text_stays_in_its_row() {
        // "Bash" + a long description (maxLines 1): one row, as macOS.
        let long = "Run a very long command description that goes on well past sixty characters";
        let r = rows(
            json!({"type": "hstack", "children": [
                {"type": "text", "props": {"text": "Bash", "font": "headline"}},
                {"type": "text", "props": {"text": long, "maxLines": 1}},
                {"type": "button", "props": {"text": "Stop", "action": "stop"}},
            ]}),
            &[],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].items[1].text, long);
        assert_eq!(r[0].items[1].max_lines, 1);
    }

    #[test]
    fn a_messages_images_become_one_row() {
        let r = rows(json!({"type": "vstack", "children": [
            {"type": "hstack", "children": [
                {"type": "image", "props": {"path": "/a.png", "width": 120, "height": 90}},
                {"type": "image", "props": {"path": "/b.png", "width": 120, "height": 90}},
            ]},
            {"type": "image", "props": {"systemImage": "clock"}},
            {"type": "image", "props": {"path": "/c.png"}},
        ]}), &[]);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].kind, r[0].images.clone(), r[0].image_w, r[0].image_h), (RowKind::Image, vec!["/a.png".to_owned(), "/b.png".to_owned()], 120.0, 90.0));
        assert_eq!((r[1].images[0].as_str(), r[1].image_w), ("/c.png", 240.0));
    }

    #[test]
    fn max_lines_cuts_text_with_show_all() {
        let r = rows(json!({"type": "text", "props": {"text": "a\nb\nc", "maxLines": 2}}), &[]);
        assert_eq!(r[0].text, "a\nb");
        assert_eq!(r[1].items[0].text, "Show all 3 lines");
        assert_eq!(r[1].items[0].action, format!("{TOGGLE}0~all"));
        assert_eq!(r[0].copy, "a\nb\nc");
        let open = rows(json!({"type": "text", "props": {"text": "a\nb\nc", "maxLines": 2}}), &["0~all"]);
        assert_eq!((open[0].text.as_str(), open[1].items[0].text.as_str()), ("a\nb\nc", "Show less"));
    }

    #[test]
    fn long_output_shows_its_first_lines() {
        let long: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let r = rows(json!({"type": "code", "props": {"text": long}}), &[]);
        assert_eq!(r[0].text.lines().count(), CLIP_LINES);
        assert_eq!(r[1].items[0].text, "Show all 500 lines");
        // Opened: rows of 40 lines, each copying the whole.
        let open = rows(json!({"type": "code", "props": {"text": long}}), &["0~all"]);
        assert_eq!(open.len(), 500 / CLIP_LINES + 1 + 1);
        assert_eq!((open[0].style.as_str(), open[1].style.as_str(), open[12].style.as_str()), ("chunk-first", "chunk-middle", "chunk-last"));
        assert_eq!(open[12].text, "line 480\nline 481\nline 482\nline 483\nline 484\nline 485\nline 486\nline 487\nline 488\nline 489\nline 490\nline 491\nline 492\nline 493\nline 494\nline 495\nline 496\nline 497\nline 498\nline 499");
        assert_eq!(open[12].copy, long);
        assert_eq!(open[..13].iter().map(|r| r.text.lines().count()).sum::<usize>(), 500);
        let one = "x".repeat(10_000);
        assert_eq!(chunks(&one).iter().map(|c| c.len()).collect::<Vec<_>>(), [4000, 4000, 2000]);
        assert_eq!(clip(&one, 0).unwrap().0.len(), CLIP_LEN);
    }

    #[test]
    fn a_replys_list_item_hangs_its_marker_and_keeps_markdown() {
        let item = |mark: &str, text: &str| json!({"type": "hstack", "children": [
            {"type": "text", "props": {"text": mark}},
            {"type": "markdown", "props": {"text": text}},
        ]});
        let r = rows(json!({"type": "vstack", "children": [item("•", "**Chip:** `+12`"), item("\u{2003}◦", "nested")]}), &[]);
        assert_eq!((r[0].label.as_str(), r[0].style.as_str(), r[0].markdown, r[0].depth), ("•", "list", true, 0));
        assert_eq!(r[0].text, "**Chip:** `+12`");
        assert_eq!((r[1].label.as_str(), r[1].depth), ("◦", 1));
    }

    #[test]
    fn a_trailing_card_is_a_sent_bubble() {
        let bubble = json!({ "type": "text", "props": { "text": "hi", "background": "accent", "align": "trailing", "padding": 10.0 } });
        let plain = json!({ "type": "text", "props": { "text": "yo", "background": "fill" } });
        let root = json!({ "type": "vstack", "children": [bubble, plain] });
        let rows = flatten(&root, &Map::new(), &HashSet::new());
        assert_eq!((rows[0].card, rows[0].card_align.as_str()), (1, "trailing"));
        assert_eq!(rows[1].card_align, "");
    }

    #[test]
    fn time_nodes_read_in_local_time() {
        // 2026-11-30 14:21 UTC, a Monday; shown at UTC+7.
        let at = 1_796_048_460;
        assert_eq!(local_time_text(at, at, 7 * 3600, false), "21:21");
        assert_eq!(local_time_text(at, at + 3600, 7 * 3600, true), "Today");
        assert_eq!(local_time_text(at, at + 86_400, 7 * 3600, true), "Yesterday");
        assert_eq!(local_time_text(at, at + 5 * 86_400, 7 * 3600, true), "Mon 30 Nov");
    }

    #[test]
    fn toggles_are_switches_checkboxes_or_chips_and_send_their_change() {
        let r = rows(
            json!({"type": "vstack", "children": [
                {"type": "toggle", "id": "pin", "props": {"text": "Pin", "value": true, "onChange": "pinned"}},
                {"type": "toggle", "id": "a", "props": {"text": "A", "toggleStyle": "checkbox"}},
                {"type": "toggle", "id": "b", "props": {"text": "B", "toggleStyle": "chip"}},
            ]}),
            &[],
        );
        let styles: Vec<&str> = r.iter().map(|r| r.items[0].style.as_str()).collect();
        assert_eq!(styles, ["switch", "checkbox", "chip"]);
        assert!(r[0].items[0].grow, "a switch on its own row reaches the right edge");
        assert_eq!(r[0].items[0].action, format!("{FLIP}pin\u{0}pinned\u{0}"));
    }

    #[test]
    fn card_pickers_fill_rows_of_their_columns() {
        let r = rows(
            json!({"type": "picker", "id": "engine", "props": {"pickerStyle": "cards", "text": "Engine", "value": "b", "options": [
                {"value": "a", "label": "A", "subtitle": "first", "icon": "bolt", "dot": "green"},
                {"value": "b", "label": "B"}, {"value": "c", "label": "C"}, {"value": "d", "label": "D"}]}}),
            &[],
        );
        assert_eq!(r.len(), 3, "the label, then two rows of three: {r:#?}");
        assert_eq!((r[1].items[0].style.as_str(), r[1].items[0].value.as_str(), r[1].items[0].fg.as_str()), ("card", "first", "green"));
        assert!(r[1].items[1].checked);
        assert_eq!(r[2].items.iter().filter(|i| i.style == "card-gap").count(), 2, "the short row keeps card widths");
    }

    #[test]
    fn a_section_in_a_card_is_a_box_with_lines_between_its_parts() {
        let root = json!({"type": "section", "children": [
            {"type": "disclosure", "props": {"style": "accordion", "title": "Manage", "expanded": true, "onChange": "acc", "footer": "What it does."}, "children": [
                {"type": "section", "props": {"title": "MCP"}, "children": [
                    {"type": "text", "props": {"text": "one"}},
                    {"type": "divider"},
                    {"type": "vstack", "children": [{"type": "text", "props": {"text": "two"}}, {"type": "text", "props": {"text": "three"}}]},
                ]},
                {"type": "section", "props": {"style": "destructive"}, "children": [{"type": "text", "props": {"text": "danger"}}]},
            ]},
        ]});
        let r = flatten(&root, &Map::new(), &HashSet::new());
        let row = |t: &str| r.iter().find(|r| r.text == t).unwrap_or_else(|| panic!("{t}: {r:#?}"));
        assert_eq!(row("What it does.").boxed, 0, "the description sits above the box");
        assert_eq!(row("MCP").boxed, 0, "so does its title");
        assert_eq!((row("one").boxed, row("one").sep), (2, false));
        assert_eq!((row("two").boxed, row("two").sep), (3, true), "a line before the next part");
        assert_eq!((row("three").boxed, row("three").sep), (4, false), "a part's rows stay together");
        assert!(r.iter().all(|r| r.kind != RowKind::Divider), "the divider is the line");
        assert_eq!((row("danger").boxed, row("danger").box_style.as_str()), (1, "danger"));
    }

    #[test]
    fn a_form_puts_picker_labels_and_hints_in_its_label_column() {
        let root = json!({"type": "form", "children": [{"type": "section", "children": [
            {"type": "picker", "id": "role", "props": {"pickerStyle": "cards", "text": "Role", "footer": "Why it matters", "columns": 2, "value": "a", "options": [
                {"value": "a", "label": "A"}, {"value": "b", "label": "B"}, {"value": "c", "label": "C"}]}},
            {"type": "picker", "id": "scope", "props": {"pickerStyle": "segmented", "text": "Manages", "footer": "Hint", "value": "x", "options": [
                {"value": "x", "label": "X"}, {"value": "y", "label": "Y"}, {"value": "z", "label": "Z"}]}},
            {"type": "hstack", "props": {"formIndent": true}, "children": [{"type": "toggle", "id": "t", "props": {"text": "Eng", "toggleStyle": "chip"}}]},
        ]}]});
        let r = flatten(&root, &Map::new(), &HashSet::new());
        let styles = |row: &Row| row.items.iter().map(|i| i.style.clone()).collect::<Vec<_>>();
        assert_eq!((r[0].items[0].text.as_str(), r[0].items[0].value.as_str()), ("Role", "Why it matters"), "{r:#?}");
        assert_eq!(styles(&r[0]), ["form-label", "card", "card"]);
        assert_eq!(styles(&r[1]), ["form-label", "card", "card-gap"], "the next row starts under the cards");
        assert!(r[1].items[0].text.is_empty());
        assert_eq!(styles(&r[2]), ["form-label", "segment-first", "segment", "segment-last", ""], "one track, kept to the left");
        assert_eq!(r[2].items[0].value, "Hint");
        assert_eq!(styles(&r[3]), ["form-label", "chip"]);
    }

    #[test]
    fn tabs_stats_and_avatars() {
        let r = rows(
            json!({"type": "vstack", "children": [
                {"type": "picker", "id": "tab", "props": {"pickerStyle": "tabs", "value": "x", "options": [{"value": "x", "label": "X"}, {"value": "y", "label": "Y"}]}},
                {"type": "hstack", "children": [
                    {"type": "text", "props": {"text": "C", "avatar": "#2F7FD0"}},
                    {"type": "vstack", "props": {"stat": true}, "children": [
                        {"type": "label", "props": {"text": "Threads", "systemImage": "clock"}},
                        {"type": "text", "props": {"text": "4"}}]},
                ]},
            ]}),
            &[],
        );
        let tabs: Vec<_> = r[0].items.iter().map(|i| (i.kind, i.style.as_str())).collect();
        assert_eq!(tabs, [(ItemKind::Button, "tab"), (ItemKind::Button, "tab"), (ItemKind::Spacer, "")], "tabs keep to the left");
        assert_eq!((r[1].items[0].style.as_str(), r[1].items[0].fg.as_str()), ("avatar", "#2F7FD0"));
        assert_eq!((r[1].items[1].style.as_str(), r[1].items[1].text.as_str(), r[1].items[1].value.as_str()), ("stat", "Threads", "4"));
    }

    // Everything a plugin can send is shown.

    #[test]
    fn a_messages_menu_and_hover_actions_reach_all_its_rows() {
        use korupsi_plugin_sdk::view::{button, hstack, text, vstack, MenuItem};
        // As Makelar Code draws a reply: its text, then Copy / Fork shown
        // on hover, the whole of it with a right-click menu.
        let reply = vstack([
            text("Done: the tests pass."),
            hstack([button("Copy", "copy:r1"), button("Fork from Here", "fork_at:r1")]).hover_only(),
        ])
        .context_menu([MenuItem::new("Copy Message", "copy:r1"), MenuItem::new("Fork from Here", "fork_at:r1")]);
        let tree = vstack([text("before"), reply]).to_json();
        let r = rows(tree, &[]);
        assert_eq!(r.len(), 3);
        assert!(r[0].menu.is_empty() && r[0].group.is_empty(), "a row outside keeps no menu");
        for row in &r[1..] {
            let actions: Vec<&str> = row.menu.iter().map(|m| m.action.as_str()).collect();
            assert_eq!(actions, ["copy:r1", "fork_at:r1"]);
            assert_eq!(row.group, r[1].group);
        }
        assert!(!r[1].group.is_empty());
        assert!(!r[1].hover_only && r[2].hover_only, "only the actions wait for the pointer");
    }

    #[test]
    fn the_nearest_menu_wins_and_a_menu_on_an_item_is_its_rows() {
        let tree = json!({"type": "vstack", "props": {"contextMenu": [{"text": "Outer", "action": "outer"}]}, "children": [
            {"type": "text", "props": {"text": "a"}},
            {"type": "hstack", "children": [
                {"type": "text", "props": {"text": "Bash", "contextMenu": [{"text": "Reveal in Finder", "action": "reveal:x", "destructive": true}]}},
                {"type": "spacer"},
                {"type": "button", "props": {"text": "Show", "action": "show"}}
            ]}
        ]});
        let r = rows(tree, &[]);
        assert_eq!(r[0].menu[0].action, "outer");
        assert_eq!(r[1].menu, vec![MenuEntry { text: "Reveal in Finder".into(), action: "reveal:x".into(), destructive: true }]);
    }

    #[test]
    fn open_in_is_left_for_the_app_to_fill() {
        let tree = json!({"type": "hstack", "props": {"contextMenu": [
            {"text": "Reveal in Finder", "action": "reveal:src/a.rs"},
            {"text": "Open in", "action": "host:open-in:src/a.rs#L3"}
        ]}, "children": [{"type": "text", "props": {"text": "Edit"}}, {"type": "button", "props": {"text": "Show", "action": "show"}}]});
        let r = rows(tree, &[]);
        assert_eq!(r[0].open_in, "src/a.rs#L3");
        assert_eq!(r[0].menu.iter().map(|m| m.action.as_str()).collect::<Vec<_>>(), ["reveal:src/a.rs"]);
    }

    #[test]
    fn an_open_drop_down_has_no_right_click_menu() {
        let tree = json!({"type": "vstack", "props": {"contextMenu": [{"text": "Outer", "action": "outer"}]}, "children": [
            {"type": "menu", "props": {"text": "Model"}, "children": [{"type": "button", "props": {"text": "Opus", "action": "m:opus"}}]}
        ]});
        let expanded: HashSet<String> = ["0.0".to_string()].into_iter().collect();
        let (body, menu) = flatten_with_menu(&tree, &Map::new(), &expanded, false);
        assert_eq!(body[0].menu.len(), 1);
        assert!(!menu.is_empty() && menu.iter().all(|m| m.menu.is_empty() && !m.hover_only));
    }

    #[test]
    fn the_composer_carries_its_history_and_picker_shortcuts() {
        use korupsi_plugin_sdk::view::{button, composer, menu};
        let model = menu("Opus", [button("Opus", "model:opus")]).shortcut("model effort");
        let tree = composer("input", "Ask…", [model])
            .history(["first", "  ", "second"])
            .on_submit_and_next("send_and_new")
            .on_edit_last("unqueue:q2")
            .to_json();
        let c = rows(tree, &[]).into_iter().find(|r| r.kind == RowKind::Composer).unwrap();
        assert_eq!(c.history, ["first", "second"], "blank prompts are left out");
        assert_eq!((c.submit_next.as_str(), c.edit_last.as_str()), ("send_and_new", "unqueue:q2"));
        let menu = c.items.iter().find(|i| i.kind == ItemKind::Menu).unwrap();
        assert_eq!(menu.shortcut, "model effort");
        assert!(menu.action.starts_with(TOGGLE));
        let plain = rows(composer("input", "Ask…", Vec::new()).to_json(), &[]).into_iter().find(|r| r.kind == RowKind::Composer).unwrap();
        assert!(plain.history.is_empty() && plain.submit_next.is_empty() && plain.edit_last.is_empty());
    }

    #[test]
    fn the_composer_keeps_its_keys_and_scroll() {
        use korupsi_plugin_sdk::view::composer;
        let tree = composer("input", "Ask…", Vec::new())
            .send_with_command_return(true)
            .scroll_on_send(false)
            .prompt_keys("allow_once", "deny")
            .to_json();
        let c = rows(tree, &[]).into_iter().find(|r| r.kind == RowKind::Composer).unwrap();
        assert!(c.send_cmd_return && c.keep_scroll);
        assert_eq!((c.empty_return.as_str(), c.empty_escape.as_str()), ("allow_once", "deny"));
        let plain = rows(composer("input", "Ask…", Vec::new()).to_json(), &[]).into_iter().find(|r| r.kind == RowKind::Composer).unwrap();
        assert!(!plain.send_cmd_return && !plain.keep_scroll && plain.empty_return.is_empty());
        assert!(!plain.editor_context);
        let ctx = composer("input", "Ask…", Vec::new()).editor_context().editor_context_parts(true, false).to_json();
        let c = rows(ctx, &[]).into_iter().find(|r| r.kind == RowKind::Composer).unwrap();
        assert!(c.editor_context && !c.context_no_file && c.context_no_selection);
    }

    #[test]
    fn secure_fields_hide_their_characters() {
        use korupsi_plugin_sdk::view::{button, hstack, text_field};
        let alone = rows(text_field("key", "API key").secure().to_json(), &[]);
        assert!(alone[0].kind == RowKind::TextField && alone[0].secure);
        let beside = rows(hstack([text_field("key", "API key").secure(), button("Save", "save")]).to_json(), &[]);
        assert!(beside[0].items[0].kind == ItemKind::TextField && beside[0].items[0].secure);
        assert!(!rows(text_field("name", "Name").to_json(), &[])[0].secure);
    }

    #[test]
    fn a_step_in_progress_pulses_and_copyable_text_has_copy() {
        use korupsi_plugin_sdk::view::{hstack, markdown, text};
        let r = rows(hstack([text("Running Bash"), text("12s")]).dot("accent").pulse().to_json(), &[]);
        assert!(r[0].pulse && r[0].dot == "accent");
        let r = rows(markdown("**hi**").copyable().to_json(), &[]);
        assert_eq!(r.len(), 2);
        let copy = r[1].items.iter().find(|i| i.kind == ItemKind::Button).unwrap();
        assert_eq!(copy.action, format!("{COPY}**hi**"));
        assert!(r[1].hover_only);
    }

    /// Every prop the SDK can send is read here, or listed with why not:
    /// a prop the plugin sends and the Slint app drops is a feature its
    /// users never see.
    #[test]
    fn every_sdk_prop_is_read_or_known_to_be_left_out() {
        const LEFT_OUT: &[(&str, &str)] = &[
            ("column", "Vibe already lays every row in the chat's column"),
            ("spacing", "rows keep the app's own spacing"),
            ("valign", "an item row lines its items up in the middle"),
            ("logo", "empty states draw their system image"),
            ("selectable", "chat text is selected by chat_select.rs"),
            ("onJumpToEnd", "the chat log reads any row; no paging to the end"),
            ("windowHidden", "Vibe keeps the plugin's toolbar (no `_toolbar` chrome yet)"),
        ];
        let sdk = include_str!("../../../plugin-sdk/src/view.rs");
        // The walker only: the tests (this list too) name props of their own.
        let here = include_str!("plugin_view.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
        let mut missing = Vec::new();
        for part in sdk.split("prop(\"").skip(1) {
            let key = &part[..part.find('"').unwrap()];
            if !here.contains(&format!("\"{key}\"")) && !LEFT_OUT.iter().any(|(k, _)| *k == key) && !missing.contains(&key) {
                missing.push(key);
            }
        }
        assert!(missing.is_empty(), "SDK props the Slint app drops: {missing:?}");
    }
}
