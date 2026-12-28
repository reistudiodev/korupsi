# Korupsi Plugins

Plugins add panels and features to Korupsi without running inside the
editor. Each plugin is its own process, started and watched by
`plugin-host`, so a plugin that crashes, hangs or leaks memory can't freeze
or crash the editor.

```
Korupsi (Slint)  ──JSON Lines──▶  plugin-host (Rust)  ──JSON-RPC──▶  your plugin
   │  draws your panel                limits, heartbeat,                (any executable)
   └─ from the view you send          restarts, logs
```

- [Installing a plugin](#installing-a-plugin)
- [Using a plugin](#using-a-plugin)
- [Writing a plugin](#writing-a-plugin)
- [plugin.json reference](#pluginjson-reference)
- [Native panels](#native-panels)
- [The panel (HTML/JS)](#the-panel-htmljs)
- [Protocol reference](#protocol-reference)
- [Themes](#themes)
- [Languages](#languages)
- [Permissions and sandbox](#permissions-and-sandbox)
- [What needs a permission](#what-needs-a-permission)
- [Limits and lifecycle](#limits-and-lifecycle)
- [Logs and debugging](#logs-and-debugging)
- [Troubleshooting](#troubleshooting)

---

## Installing a plugin

Plugins are separate from the editor: Korupsi works with none installed,
and each plugin is its own file, `<name>-<version>.korupsiplugin`. Install
only the ones you want — for example just Claude Code.

**Install** — any of these:

- double-click the `.korupsiplugin` file in Finder (or drop it on
  Korupsi's Dock icon);
- **Korupsi ▸ Install Plugin…**, the command palette's **Plugins: Install
  Plugin…**, or **Install Plugin…** in the plugin panel;
- **Korupsi ▸ Settings… (⌘,) ▸ Plugins**: the **+** button, or drop the
  file on the list.

Korupsi checks the plugin first (valid `plugin.json`, its program present,
no links out of its folder), then asks: *Do you want to install “Claude
Code” 0.1.0?*, with its description and the access it will ask for. An
installed plugin with the same name is replaced (*Do you want to replace
“Claude Code” 0.1.0 with version 0.2.0?*); the old copy goes to the Trash.
Panels using it restart with the new version. A plain plugin folder (with a
`plugin.json`) can be chosen too.

Installing doesn't grant anything: the first time the plugin runs in a
folder, its panel asks for the access it needs.

**Uninstall:** Settings ▸ Plugins, select it, **−** (or right-click ▸
Uninstall…). It stops in every window and moves to the Trash; its
permission decisions are forgotten.

Installed plugins live in `~/Library/Application Support/Korupsi/plugins/`
(**Show Plugins Folder** in Settings ▸ Plugins). To use a different folder
while developing, start Korupsi with `KORUPSI_PLUGINS_DIR=/path/to/plugins`.

### Building plugin files

The app build (`make run`, `make app`) builds no plugins.
Each plugin is packaged on its own into `dist/plugins/`:

```sh
make plugin NAME=makelar-code       # dist/plugins/makelar-code-0.1.0.korupsiplugin
make plugins                        # every plugin in plugins/ and examples/
make install-plugin NAME=makelar-code  # development: package and install, no prompt
```

`NAME` is the plugin's folder under `plugins/` or `examples/`. A package is
a zip of the plugin's folder:

```
makelar-code/
├── plugin.json      manifest (required)
├── makelar-code     the executable named by "entry"
└── ui/ themes/ grammars/   panel files, themes and language grammars, if any
```

### Requirements

- The executable must be built for this Mac (arm64 or universal) and be
  executable (`chmod +x`).
- A plugin downloaded from the internet is quarantined by macOS. If it
  won't start, clear the flag:
  `xattr -dr com.apple.quarantine "<plugin folder>"`.
- Plugins run in a macOS sandbox: they can't read your files, use the
  network or touch other apps unless you allow it (see
  [Permissions and sandbox](#permissions-and-sandbox)). Still prefer
  plugins you trust: what you allow, they can use.

---

## Using a plugin

- **View ▸ Show Plugin Panel** (⌥⌘0), or **Show Plugin Panel** in the
  Command Palette (⇧⌘P), opens the panel on the right of the window.
- With several plugins installed, click the title in the panel header to
  switch.
- Closing the panel keeps the plugin running for 5 minutes, so reopening it
  is instant and keeps the plugin's state. After 5 idle minutes it is
  stopped, and starts again the next time you use it.
- If a plugin misbehaves, a banner in the panel says why ("used too much
  memory and is restarting", …). After 3 crashes within a minute it stays
  stopped until you click **Restart**.

---

## Writing a plugin

Any executable that speaks the [protocol](#protocol-reference) over
stdin/stdout works. In Rust, the SDK does the protocol for you.

### 1. Create the crate

Inside this repository, add it to the workspace `members` in `Cargo.toml`
(as `examples/chat-plugin` is), or make a standalone crate:

```toml
# my-plugin/Cargo.toml
[package]
name = "my-plugin"
version = "0.1.0"
edition = "2021"

[dependencies]
korupsi_plugin_sdk = { path = "../plugin-sdk" }   # path to this repo's plugin-sdk
serde_json = "1"
```

### 2. Implement `Plugin`

```rust
use korupsi_plugin_sdk::{run, send_ui_update, Plugin};
use serde_json::{json, Value};

struct MyPlugin {
    clicks: u32,
}

impl Plugin for MyPlugin {
    // Called for every postMessage from your panel.
    fn on_ui_event(&mut self, params: Value) {
        if params["type"] == "button:clicked" {
            self.clicks += 1;
            // Arrives in the panel as window.onPluginMessage(...)
            send_ui_update(json!({ "type": "counter", "value": self.clicks }));
        }
    }
}

fn main() {
    run(MyPlugin { clicks: 0 });
}
```

The `Plugin` trait:

| Method                                                                          | When                                                                              | Default            |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | ------------------ |
| `on_initialize(&mut self, params: &InitializeParams)`                         | Once, before anything else. `params.protocol_version`, `params.host_version`. | nothing            |
| `on_ui_event(&mut self, params: Value)`                                       | An event from your panel.                                                         | nothing            |
| `on_request(&mut self, method: &str, params: Value) -> Result<Value, String>` | A request from the host with an `id`; the result is sent back.                  | "method not found" |

Helpers:

| Function                           | Sends                                                                            |
| ---------------------------------- | -------------------------------------------------------------------------------- |
| `send_ui_update(payload)`        | `ui:update` — data for your panel                                             |
| `editor_request(action, params)` | `editor:request` — ask the editor to act (accepted, not acted on yet) |

Rules:

- **stdout is the protocol.** Log with `eprintln!`; stderr goes to your
  plugin's [log file](#logs-and-debugging). A stray `println!` that isn't
  JSON is dropped (plugin-host notes it on its own stderr, i.e. the
  terminal running Korupsi).
- Heartbeats (`ping`) are answered by the SDK between messages. A handler
  that blocks for more than 30 seconds gets the plugin restarted as
  unresponsive; do long work on a thread and `send_ui_update` when done.
- Exit when stdin closes (the SDK's `run` returns then). That is how the
  editor stops you gracefully; SIGTERM follows, then SIGKILL after 2 s.

### 3. Write plugin.json and the panel

See [plugin.json reference](#pluginjson-reference) and
[The panel](#the-panel-htmljs). `examples/chat-plugin` is a complete,
small example of all three parts.

### 4. Package and install

```sh
scripts/package-plugin.sh path/to/my-plugin            # dist/plugins/my-plugin-<version>.korupsiplugin
scripts/package-plugin.sh path/to/my-plugin --install  # and install it now
```

This runs `cargo build --release -p <crate name>`, copies the binary,
`plugin.json`, `ui/` and `themes/` into `path/to/my-plugin/dist`, zips
that as `dist/plugins/<name>-<version>.korupsiplugin` (the file you give
users), and with `--install` also copies it into the Plugins folder
(honouring `KORUPSI_PLUGINS_DIR`). The script expects the binary to have the crate's
name and the crate to be a member of this workspace.

### Plugins in other languages

Read JSON-RPC lines from stdin, write JSON lines to stdout, and:

1. answer `initialize` and `ping` requests (`{"jsonrpc":"2.0","id":<same id>,"result":...}`);
2. handle `ui:event` notifications;
3. send `ui:update` notifications for your panel.

---

## Native panels

A plugin can describe its panel instead of shipping HTML: it sends a tree
of components and the editor draws it with its own UI toolkit (Slint). The panel looks and
behaves like the rest of the app (Light/Dark, accessibility, keyboard), and
costs far less: a WebView panel starts 3 WebKit processes (~90–110 MB in
total for the chat example), a native one starts none.

Set `"ui": { "type": "declarative", "panel": "inspector", "title": "…" }`
in plugin.json (no `ui.entry`), then write the plugin as an *app*: keep
state, describe it in `view`, react in `on_action`. The SDK
redraws after every action and when the panel opens, so you never send
updates by hand.

**Rust** (`korupsi_plugin_sdk`, full example: `examples/native-chat`):

```rust
use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::view::*;

#[derive(Default)]
struct Counter { clicks: u32 }

impl App for Counter {
    fn view(&self) -> Node {
        vstack([
            text(&format!("{} clicks", self.clicks)).font("headline"),
            button("Click", "click").prominent(),
        ])
        .padding(12.0)
    }

    fn on_action(&mut self, action: &str, _values: &Values, _ui: &mut Ui) {
        if action == "click" { self.clicks += 1; }
    }
}

fn main() { run_app(Counter::default()) }
```


### Components

| Component | Draws |
|---|---|
| `vstack`, `hstack` | Stacks (`.spacing`) |
| `scroll` | Lazy scrolling column; `.stick_to_bottom()` follows new rows |
| `list`, `section`, `form` | Source list / grouped form |
| `spacer`, `divider` | |
| `text`, `markdown`, `label`, `image` | Text, inline Markdown, icons |
| `progress`, `empty_state` | Spinner/bar, native empty state |
| `code`, `disclosure` | Code block (monospaced, scrolls sideways); collapsible section (`.expanded()`) |
| `composer` | Chat input box: growing field, a toolbar inside the box (children before a `spacer` left, after it right) and send, which becomes Stop with `.busy(true)` + `.stop_action(…)`. `.completions("/", […])`: typing the trigger first lists the entries above the field, filtered in the editor as the user types (↑↓, Return / Tab inserts, Esc closes) |
| `menu` | Native pop-up menu titled with the current choice (`.chip()`, `.subtitle(…)`, `.icon(…)`); items are buttons (`.checked(true)` = checkmark), sections and dividers |
| `timeline` | Steps joined by a vertical line; each step's dot comes from `.dot("green"/"red"/"gray"/"accent")`, `.pulse()` while in progress |
| `activity` | "✻ Running Bash… 12s · 450 tokens": an animated mark (still with Reduce Motion), text and muted detail |
| `time` | A time of day in the user's format (seconds since 1970) |
| `button` | Sends its action |
| `text_field`, `toggle`, `picker` | Inputs; values arrive with every action |

**Right-click menus.** `.context_menu([MenuItem::new("Copy", "copy:1"), …])`
on any node gives every row it draws that menu (the nearest one wins; a menu
on an item of an `hstack` is the whole row's). `.hover_only()` draws a node
only while the pointer is over its message (the rows sharing that menu).
`MenuItem::open_in(path, line)` adds **Open in ▸**: the editor lists the
code editors installed there (VS Code, Cursor, Windsurf, Zed, Sublime Text,
Xcode, JetBrains IDEs) and opens `path` (relative to the workspace, or
absolute) at `line` in the one picked; the plugin gets no action for it.

Modifiers on any node: `font`, `foreground`, `background`, `padding`,
`corner_radius`, `align` (full width, leading/center/trailing), `spacing`,
`selectable`, `disabled`, `help`, `max_lines`, `bordered`, `top_aligned` (hstack), and `id` (stable identity — give rows an
id so long lists update cheaply). Buttons: `prominent`, `borderless`,
`icon`. Text fields: `on_submit`, `multiline(n)`, `value`. Toggles and
pickers: `on_change`. Colors are names the editor maps to system colors
(`accent`, `fill`, `secondary`, `onAccent`, `red`, …), so plugins follow the
user's theme.

Input values live in the editor while the user types and are sent with
each action (`values["input"]`); change them with `ui.set_value` (e.g. clear the field after sending). For updates that
don't come from an action (a streamed reply on a background thread), call
`render`, or `patch(id, node)` to replace one subtree.

Unknown components draw nothing, so a plugin written for a newer editor
still opens in an older one. Trees are limited to 48 levels and 20,000
nodes.

### Long chats: the chat log

A chat sent as JSON has to be paged: the editor can't ask a plugin process
for rows while it draws, so the plugin sends a window of rows and swaps it
near either end (`on_reach_top` / `on_reach_bottom`), and every swap costs
the editor a frame or more. For a long conversation, write the rows to a
**chat log** instead: a file in the plugin's data folder that the editor maps
read-only and reads any row of synchronously, like the code editor reads a
file (format and design: `plugin-sdk/src/chatlog.rs`,
[chat-shared-memory-plan.md](chat-shared-memory-plan.md)).

```rust
use korupsi_plugin_sdk::chatlog::{self, ChatLog};

// Once, in the plugin's data folder (`initialize`'s `dataDirectory`).
let mut log = ChatLog::create(&data_dir.join("chat").join(format!("{}.kcl", std::process::id())))?;

// Every render: all rows. A row's record is reused when it didn't change.
log.set_rows(&chatlog::rows(blocks))?;          // blocks: what the scroll would hold
let chat = scroll(window).stick_to_bottom().chat_log(&log.path().display().to_string());

// A row that changed (a streamed reply): replace it, then say so.
log.replace(&row)?;
app::chat_log_changed(&log.path().display().to_string(), log.seq());
```

- `chatlog::rows` turns blocks into rows the way the editor's chat list does:
  a `timeline`'s steps become rows of their own; give rows an `id`.
- The editor answers with the action **`chat_log_reader`** once it reads the
  log. From then on the scroll node can name the log and hold no children,
  and changes go out as `ui:chatLog` instead of patches. It sends
  **`chat_log_failed`** if it can't read the file; send the window again.
- Keep sending the window until `chat_log_reader` arrives: an older editor,
  or one with the log turned off (`KORUPSI_CHATLOG=0`), only reads JSON.
- The editor only opens logs under the plugins' data folder, checks every
  offset, and skips rows that don't decode. Replaced records are dropped
  when they outweigh the live ones (the file is rewritten and renamed over
  itself). Logs of processes that ended are removed by `plugins/makelar-code`
  at start; do the same for yours.

---

## plugin.json reference

```json
{
  "name": "chat-plugin",
  "version": "0.1.0",
  "entry": "chat-plugin",
  "activationEvents": ["onPanel"],
  "ui": {
    "type": "webview",
    "panel": "inspector",
    "entry": "ui/index.html",
    "title": "Chat"
  },
  "permissions": {
    "workspace": "read",
    "network": { "allowed": true }
  }
}
```

| Field                | Required    | Rules                                                                   |
| -------------------- | ----------- | ----------------------------------------------------------------------- |
| `name`             | yes         | 1–64 chars of `a-z 0-9 - _`. Unique; also names the log file.        |
| `version`          | yes         | Any non-empty string.                                                   |
| `entry`            | yes, unless only contributing | Executable path relative to the plugin folder; no `..`, not absolute. Optional for a plugin that only contributes themes or languages. |
| `activationEvents` | no          | Reserved. Plugins start when their panel opens.                         |
| `ui.type`          | with `ui` | `"declarative"` (native panel) or `"webview"` (HTML).              |
| `ui.panel`         | with `ui` | `"inspector"` — the right-hand panel.                                |
| `ui.entry`         | webview     | HTML file relative to the plugin folder. Not used by `declarative`.   |
| `ui.title`         | with `ui` | Shown in the panel header.                                              |
| `permissions.workspace` | no     | `"none"` (default), `"read"` or `"readwrite"`: the open workspace folder. |
| `permissions.network`   | no     | `{"allowed": true}` for outgoing connections. All or nothing (`allowedHosts` is informational). |
| `permissions.fullAccess` | no    | `true`: no sandbox at all (for plugins that drive general tools, like Claude Code). The user sees an explicit warning. |
| `permissions.editor`    | no     | `"read"` or `"edit"`: the [editor API](#editor-api). Not implied by `fullAccess`. |
| `limits`                | no     | `{"memoryMb", "cpuSecs", "idleSecs", "openFiles"}` replacing the defaults; `0` CPU or idle = no limit. Memory ≤ 8192 MB, open files 16–10240. |
| `contributes.themes`    | no     | Color themes (see [Themes](#themes)). A plugin with only contributions needs no `entry`. |
| `contributes.languages` | no     | Syntax highlighting grammars (see [Languages](#languages)). |

The editor validates the manifest when it loads plugins (rules live in
`rust-core/src/plugin_manifest.rs`). An invalid plugin is skipped and the
reason is logged (`Plugin skipped: …` in Console.app / the terminal).

---

## The panel (HTML/JS)

> **Note:** the desktop app draws [native panels](#native-panels) only. A
> `"webview"` panel still passes the manifest check, but the app doesn't show
> HTML panels yet, so write new plugins with a native panel.

The panel is a web view that loads `ui.entry`. It can load files from
the plugin folder only: links to other folders or to http(s) are blocked,
and storage is not shared or persisted. Network access belongs in the
plugin process, not the page.

Talk to your plugin:

```js
// page → plugin (arrives in on_ui_event). Must be an object with a string "type"; max 1 MB.
window.webkit.messageHandlers.pluginBridge.postMessage({ type: "chat:send", text: "hi" });

// plugin → page (whatever you passed to send_ui_update)
window.onPluginMessage = (message) => {
  if (message.type === "chat:response") { /* render message.text */ }
};
```

Guidelines:

- Send **structured data** (`{type, ...}`), not HTML, and render with
  `textContent`, never `innerHTML` with plugin data. Structured messages
  are also what lets the same plugin work with the future native
  (declarative) panels.
- Use a strict Content Security Policy, as the example does:
  `default-src 'none'; script-src 'self'; style-src 'self'`.
- Match the editor: use the system font, and the CSS variables the editor
  injects, `--korupsi-bg` and `--korupsi-fg`. `prefers-color-scheme`
  follows the editor's Light/Dark setting.

```css
body {
  background: var(--korupsi-bg, Canvas);
  color: var(--korupsi-fg, CanvasText);
  font: 13px -apple-system, system-ui, sans-serif;
}
```

---

## Protocol reference

The contract is stable: fields may be added, never changed.

### Editor ↔ plugin-host (JSON Lines on the host's stdin/stdout)

| Direction      | `type`            | Fields                                                  |
| -------------- | ------------------- | ------------------------------------------------------- |
| editor → host | `spawn`           | `plugin: {name, entry, args?, permissions?, limits?}` |
| editor → host | `kill`            | `name`                                                |
| editor → host | `ui:event`        | `plugin`, `params`                                  |
| editor → host | `editor:response` | `plugin`, `params: {id, result}` or `{id, error}`   |
| editor → host | `editor:event`    | `plugin`, `params: {type: "activeFile", path}`      |
| host → editor | `host:ready`      | `version`                                             |
| host → editor | `plugin:spawned`  | `plugin`, `pid`                                     |
| host → editor | `plugin:message`  | `plugin`, `payload` (the plugin's message)          |
| host → editor | `plugin:exited`   | `plugin`, `code`, `signal`, `reason`            |
| host → editor | `plugin:disabled` | `plugin`, `crashes`                                 |
| host → editor | `error`           | `message`, `plugin?`                                |

`reason` is one of `crash`, `cpu`, `memory`, `unresponsive`, `protocol`
(restarted automatically) or `idle`, `user`, `shutdown`, `exit` (not
restarted).

### plugin-host ↔ plugin (JSON-RPC 2.0, one message per line)

| Direction      | `method`         | Kind         | Params                             |
| -------------- | ------------------ | ------------ | ---------------------------------- |
| host → plugin | `initialize`     | request      | `{protocolVersion, hostVersion, workspace, permissions: {workspace, network, fullAccess, editor}, dataDirectory}` |
| host → plugin | `ping`           | request      | — (answer `"pong"`)             |
| host → plugin | `ui:event`       | notification | `{type, ...}` from the panel; native panels send `{type:"panel:opened"}` and `{type:"action", action, values}` |
| plugin → host | `ui:update`      | notification | `{type, ...}` for a WebView panel |
| plugin → host | `ui:render`      | notification | `{root}` — a native panel's tree  |
| plugin → host | `ui:patch`       | notification | `{id, node}` — replace one subtree |
| plugin → host | `ui:setValues`   | notification | `{values}` — set input values     |
| plugin → host | `ui:chatLog`     | notification | `{path, seq}` — the chat log changed; see [Long chats](#long-chats-the-chat-log) |
| plugin → host | `editor:request` | notification | `{id, method, params}` — see [Editor API](#editor-api) |
| host → plugin | `editor:response`| notification | `{id, result}` or `{id, error}`   |
| host → plugin | `editor:event`   | notification | `{type: "activeFile", path}`      |

---

## Themes

A theme plugin is just data: no program, no permission. plugin.json
lists the themes (no `entry`):

```json
{
  "name": "dracula-theme",
  "version": "0.1.0",
  "contributes": {
    "themes": [
      { "id": "dracula", "label": "Dracula", "appearance": "dark", "path": "themes/dracula.json" }
    ]
  }
}
```

and each theme is a JSON file of colors (`#RRGGBB` or `#RRGGBBAA`):

```json
{
  "colors": { "editor.background": "#282A36", "editor.foreground": "#F8F8F2", "accent": "#BD93F9" },
  "tokens": { "keyword": "#FF79C6", "string": "#F1FA8C", "comment": "#6272A4" }
}
```

Users pick it in **View ▸ Color Theme** (or "Color Theme: …" in the Command
Palette). `appearance` sets the window chrome (dark or light); choosing an
Appearance in View ▸ Appearance goes back to the built-in theme. Anything a
theme leaves out comes from the built-in Dark or Light theme.

| `colors` key | Colors |
|---|---|
| `editor.background`, `editor.foreground` | Editor and the window surface; main text |
| `sidebar.background`, `rail.background` | Sidebar areas |
| `tab.activeBackground`, `input.background` | Selected tab; text fields |
| `border`, `border.active` | Separators; focused borders |
| `text.secondary`, `text.muted` | Secondary and faint text (line numbers) |
| `accent`, `status.success` | Highlights; success indicators |
| `find.match`, `find.current`, `find.currentBorder` | Find highlights (use alpha) |
| `terminal.background`, `terminal.foreground` | Terminal surface and text (default: the editor's) |
| `terminalCursor.foreground`, `terminal.selectionBackground` | Terminal cursor; selection (use alpha) |
| `terminal.ansiBlack` … `terminal.ansiWhite` | The 8 ANSI colors programs print with (`Red`, `Green`, `Yellow`, `Blue`, `Magenta`, `Cyan` in between) |
| `terminal.ansiBrightBlack` … `terminal.ansiBrightWhite` | Their bright variants |

The terminal keys use VS Code's names, so a VS Code theme's terminal colors
can be copied over as they are.

`tokens`: `keyword`, `type`, `string`, `comment`, `number`, `function`,
`attribute`, `variable`, `heading` — either `"#hex"` or `{ "color": "#hex" }`.
Unknown keys and bad colors are skipped and logged (`Theme …:` in the
console); the rest of the theme still applies. Full example:
`examples/dracula-theme` (Dracula and Solarized Light).

`shape` (optional, Slint app only) changes how boxes are drawn, not just
their colors. Leave it out for the built-in look.

```json
"shape": { "radius": 0, "borderWidth": 2, "buttonBorder": 2, "shadowX": 3, "shadowY": 3, "shadowColor": "#000000", "buttonWeight": 700 }
```

| `shape` key | Meaning | Built in | Range |
|---|---|---|---|
| `radius` | Corner radii are multiplied by it (`0` square corners; circles stay round) | `1` | 0–2 |
| `borderWidth` | Border of fields, cards, pickers, the chat composer and dialogs, px | `1` | 0–4 |
| `buttonBorder` | Border (in `border` color) on buttons that have none: filled and primary ones, px | `0` | 0–4 |
| `shadowX`, `shadowY` | A hard shadow (no blur) under buttons, fields, cards and dialogs, px; it goes away while a button is pressed. `0`, `0`: the built-in soft shadows | `0` | −8–8 |
| `shadowColor` | The hard shadow's color | `#000000` | |
| `buttonWeight` | Font weight of button labels | `400` | 100–900 |

Out-of-range numbers are clamped; bad values are ignored. Full example:
`plugins/neubrutalism-theme` (square, thick black lines, hard shadows).

---

## Languages

Syntax highlighting is a plugin too: the editor hard-codes no language,
and with none installed every file is drawn as plain text. Seven languages
ride inside the app — Rust, Swift, JavaScript/TypeScript, Python, PHP, JSON
and Markdown. They show up in **Settings ▸ Plugins** and can be removed
there; **Restore Bundled Languages** brings them back. Each lives in its own
folder under `plugins/languages/`, one folder per language.

A language plugin is data only — no program, no permission — like a theme:

```json
{
  "name": "language-rust",
  "version": "0.1.0",
  "contributes": {
    "languages": [
      { "id": "rust", "label": "Rust", "extensions": ["rs"], "path": "grammars/rust.json" }
    ]
  }
}
```

`extensions` are lowercase and have no dot. The first plugin claiming an
extension wins; a duplicate is logged and ignored. Install one like any
other plugin: `make install-plugin NAME=languages/rust`.

The app packages (`make app`, `scripts/build-desktop-package.sh`) carry
every folder under `plugins/languages/` with them. A plain build
(`make run`) has none, so it uses `plugins/languages/` from a folder above
its executable instead. Set
`KORUPSI_BUNDLED_PLUGINS_DIR` to try another grammar folder without
installing it.

### Grammar JSON

The editor's tokenizer is generic; everything language-specific is in the
grammar file. Every field is optional.

| Field | Engine | Meaning |
|---|---|---|
| `engine` | all | `"code"` (default), `"json"` or `"markdown"` |
| `lineComments` | code | Comment prefixes, e.g. `["//", "#"]` |
| `stringDelimiters` | code, json | Opening quote characters, one char each: double quote, single quote, backtick |
| `stringEscape` | code | Escape character (default `\`) |
| `keywords` | code, json | Words drawn as keywords |
| `types` | code | Words drawn as types |
| `variablePrefix` | code | e.g. `"$"`: `$name` takes the variable color |
| `annotationPrefix` | code | e.g. `"@"`: `@name` takes the attribute color |
| `functionCallSuffix` | code | e.g. `"!"`: `name!` counts as a call (Rust macros) |
| `uppercaseIsType` | code | A capitalized identifier is drawn as a type |
| `jsonKeys` | json | A string before `:` is a key (variable color) |
| `linePrefixes` | markdown | `[{"prefix": "#", "kind": "heading"}]` colors the whole line |
| `inlineSpans` | markdown | `[{"open", "close", "kind"}]`: spans inside a line, e.g. inline code |

Token kinds are `keyword`, `type`, `string`, `comment`, `number`,
`function`, `attribute`, `variable`, `heading` — the same names themes
use under `tokens`.

```json
{
  "engine": "code",
  "lineComments": ["//"],
  "stringDelimiters": ["\"", "'"],
  "keywords": ["as", "fn", "impl", "let", "match", "pub", "struct", "use"],
  "types": ["Option", "Result", "String", "Vec"],
  "functionCallSuffix": "!",
  "uppercaseIsType": true
}
```

Highlighting runs per line (that is what keeps large files fast), so there
is no cross-line state: a block comment such as `/* … */` spanning lines is
not colored, and an unterminated string colors to the end of its line.
Broken grammars are skipped with a `Language … skipped:` log line; the
other languages keep working.

### Folding and Jump to Definition

The same grammar file can describe structure. The editor core (Rust) reads
these fields; no plugin code runs and nothing is indexed in the background:
folds are recomputed for the open file a moment after it changes, and a
definition is looked up only when asked.

| Field | Meaning |
|---|---|
| `blockComments` | `[["/*", "*/"]]`: comments that may span lines (folding skips brackets inside them) |
| `brackets` | `[["{", "}"], ["[", "]"]]`: single-character pairs that fold when they span lines |
| `folding` | `{"strategy": "brackets"}` or `{"strategy": "indent"}` (Python); `"blockComments": true` folds multi-line comments; `"minLines"` (default 2) |
| `wordPattern` | Regex for an identifier; `WORD` in the patterns below stands for it |
| `definitions` | `[{"pattern": "…(?<name>WORD)…", "kind": "function"}]`: where a name is defined |
| `imports` | Patterns with groups `path` and any of `default`, `named` (`a, b as c`), `namespace` |
| `importResolution` | `extensions` to try, `indexFiles` (`index`), `tsconfigPaths` (aliases such as `@/` from tsconfig.json / jsconfig.json) |
| `defaultExport` | Pattern for `export default …`, with an optional `name` group |

Strings (including multi-line template literals with `${…}`) and comments
are recognized, so a `{` in a string never starts a fold and a name in a
comment is never a definition. Words in `keywords` are never definitions.
Files over 4 MB get no folding.

**Jump to Definition** (⌘-click, or Navigate ▸ Jump to Definition ⌃⌘J)
looks in this order:

1. An import binding: the path is followed (relative, folder `index`, or a
   tsconfig alias) and the name is found in that file: `b` for
   `import { b as c }`, the `export default` for a default import, `name`
   for `ns.name` with `import * as ns`. A package (`react`) stops at the
   import line.
2. This file: the nearest definition above, else the first one.
3. The workspace: every file of the language (`.gitignore` respected,
   `node_modules` skipped, open files with their unsaved edits); several
   results come as a menu.

Navigate ▸ Go Back (⌃⌘←) returns to where the jump started. These are
patterns, not a type checker: `obj.method()` finds any definition named
`method`. `plugins/languages/javascript` has the full set; the other bundled
languages define folding only.

---

## Permissions and sandbox

Every plugin runs inside a macOS sandbox (Seatbelt). By default it can use
only its own folder, a private temp folder (`$TMPDIR`) and a private data
folder (`dataDirectory` / `$KORUPSI_PLUGIN_DATA`, kept across runs). Your
files, other apps and the network are blocked by the kernel — "Operation
not permitted", whatever language or library the plugin uses, and for any
program it starts.

**Asking for more.** Declare it in plugin.json:

```json
"permissions": { "workspace": "read", "network": { "allowed": true } }
```

The first time the panel opens in a workspace, the panel shows the request
("“Native Chat” would like to: Read files in “ObsidianCode”") with **Allow**
and **Don't Allow** — inside the panel, so the editor stays usable while you
decide. The answer is remembered per plugin and workspace; a plugin that
later asks for more asks again. Change it with **⋯ ▸ Review Permissions…**
in the panel header (the plugin restarts with the new grants).

**Using it.** After Allow, read and write with your language's normal file
APIs — no special API. The plugin runs *in* the workspace (current
directory), and `initialize` tells it the path and what was granted:

```rust
fn on_initialize(&mut self, params: &InitializeParams) {
    self.workspace = params.workspace.clone();      // None if not allowed
    let can_write = params.permissions.workspace == "readwrite";
}
// later
let text = std::fs::read_to_string("src/main.rs")?;  // relative to the workspace
```

Paths outside the workspace fail even when access is granted. Each
workspace window runs its own instance of a plugin, sandboxed to that
window's folder.

The disk doesn't know about unsaved edits, the active tab or the
selection; for those, use the [editor API](#editor-api).

## Editor API

A plugin that declares `"permissions": {"editor": "read"}` (or `"edit"`)
can ask the editor itself. The user is asked first, like for any other
permission, and the grant is per folder. Only the plugin shown in the
panel may call it, and only on files inside the open folder; every other
request is answered with an error, never left waiting.

| Method               | Access | Params                                          | Result |
| -------------------- | ------ | ----------------------------------------------- | ------ |
| `editor/openFile`    | read   | `{path, line?, character?}`                     | `null` |
| `editor/activeFile`  | read   | `{includeText?}`                                | `{path, relativePath, dirty, selection?: {start, end, text?}, text?}`, or `null` without a file |
| `editor/chooseFiles` | read   | `{prompt?, multiple?, images?}`                 | `{paths}` (empty if cancelled) |
| `editor/showDiff`    | edit   | `{path, proposed, original?, title?, apply?}`   | `{accepted}` |

Positions are LSP-style: 0-based `line`, `character` in UTF-16 code units.
`path` is absolute or relative to the workspace. `editor/showDiff` shows
a sheet with the diff and **Reject / Accept**; `original` defaults to the
open tab's text (unsaved edits included) or the file on disk. With
`apply: true` an accepted change goes into the open tab as one undoable
edit (left unsaved, like any edit) or, if the file isn't open, is written
to disk. While the user switches tabs the plugin gets `editor:event
{type: "activeFile", path}`.

In Rust, `korupsi_plugin_sdk::editor`:

```rust
use korupsi_plugin_sdk::editor;

// In an App: the answer comes to on_editor_reply("active", …), then the panel redraws.
editor::request_tagged("active", "editor/activeFile", json!({}));

// Anywhere: a closure on the message thread.
editor::request_with("editor/openFile", json!({"path": "src/main.rs", "line": 41}), |_| {});

// From your own thread only (it blocks): request(method, params, timeout).
```

A composer can borrow two things from the editor (`korupsi_plugin_sdk::view`):
`.file_mentions()` lists the workspace's files when the user types `@`
(the editor lists and filters them; the plugin only gets the pick), and
`.editor_context()` shows the active file or selection as a chip; the
submit action's values then hold `<id>Context` (`"src/main.rs#L10-20"`).
The chip needs `"editor": "read"`. **View ▸ Add Selection to Chat** (⌥⌘K)
inserts `@<reference>` into the open panel's composer.

A Markdown link can also run a plugin action, like a button: link to
`korupsi_plugin_sdk::markdown::action_url("open:42:src/main.rs")`
(`korupsi-action:…`). The editor sends it as an `action` event instead of
opening a URL. A paragraph with such links isn't selectable, so clicks
reach the links.

`examples/editor-demo` calls every method (`make install-plugin
NAME=editor-demo`).

---

## Example: Makelar Code

`plugins/makelar-code` is a first-party plugin: coding agents in a native
panel. Its main engine drives the user's own Claude Code (`claude`,
installed with npm or from claude.com/code) in stream-json mode — the
interface Claude Code offers for editors — and draws the conversation
natively; other engines (Codex, Gemini, Antigravity, Makelar and more) use
the same panel:

- replies stream in as Markdown (paragraphs, headings, lists, code blocks);
- every tool call is a collapsible row (Read, Edit, Run…) with its input
  and output;
- every edit or command Claude wants is an **Allow / Deny** card in the
  panel (Claude Code's own permission system, answered by you);
- one input box like the Claude Code extension's: a growing field, and
  inside the box a **model · effort** chip (Fable 5.1, Opus 5.5, Sonnet
  5.5, Haiku 5.5 or the default; effort levels as the installed `claude`
  lists them, e.g. low … max, or thinking budgets on older versions), the
  session cost, the **permission mode** menu (Ask before edits, Edit
  automatically, Plan mode, Auto — only modes the installed version
  accepts) and send, which becomes Stop while Claude works. Changing a
  setting keeps the conversation (`--resume`); a mode change during a turn
  applies at once;
- **slash commands**: type `/` for every command your Claude Code offers
  in this workspace — built-ins (`/compact`, `/init`, `/context`,
  `/review`…), the project's `.claude/commands` and skills, your own
  skills and plugin commands — with what each one takes and does. The
  list comes from Claude Code itself (asked once when the panel starts;
  nothing is sent to the model) and is filtered as you type. `/clear`
  starts a new conversation in the panel; terminal-only commands
  (`/color`, `/focus`…) aren't listed;
- **Always Allow** on requests that come with Claude Code's suggested
  rule, so it stops asking for that kind of action;
- in Plan mode, Claude's plan as a card with **Keep Planning**,
  **Approve** and **Approve & Edit Automatically**;
- Claude's questions (AskUserQuestion) as a card: each question with its
  options (one or several), a field for another answer, **Submit** and
  **Dismiss**; a single one-choice question is answered by picking;
- file references open in the editor: paths in a finished reply
  (`src/main.rs:42`, or a link to a workspace file) are links, and file
  tools (Read, Edit, Write) have an **Open in Editor** button. This uses
  the [editor API](#editor-api) (`"editor": "read"`);
- **x% context** in the composer once a turn reported the model's window,
  orange from 80%, where `/compact` helps;
- **@-mentions**: type `@` for the workspace's files (gitignore-aware,
  listed and filtered by the editor); the pick goes in as `@path`, which
  Claude Code reads;
- the active file or selection as a chip in the composer
  (`main.rs:10–20`), sent as `@src/main.rs#L10-20` unless you click it
  away; **View ▸ Add Selection to Chat** (⌥⌘K) puts that reference in the
  field;
- Stop, New, and the session's cost.

It asks for `fullAccess` (Claude Code runs git, cargo, npm… and reads its
login from `~/.claude` and the Keychain), so the panel shows the full-access
warning first. Build it with `make plugin NAME=makelar-code`
and open `dist/plugins/makelar-code-0.1.0.korupsiplugin` (or
`make install-plugin NAME=makelar-code` while developing). If `claude` isn't
found, the panel says how to install it; `KORUPSI_CLAUDE=/path/to/claude`
overrides the search (login shell PATH, then ~/.claude/local, ~/.local/bin,
Homebrew).

Streaming is cheap for the editor: the plugin sends at most one batch every
33 ms and patches only the message being written (`ui:patch`), never the
whole conversation per token.

---

## What needs a permission

Two kinds of things a plugin can add:

- **Contributions** — data the editor uses itself. No plugin code runs, so
  nothing to allow; the editor reads the files.
- **Capabilities** — the plugin's own code getting at something. You allow
  them once per workspace (see above); the sandbox blocks the rest.

| Plugin feature | Kind | Needs | Asks you? |
|---|---|---|---|
| Color theme, text colors, syntax colors | Contribution | `contributes.themes` | No |
| Syntax highlighting rules for a language (Rust, JS…) | Contribution | `contributes.languages` | No |
| File icons, snippets, language definitions | Contribution *(planned)* | — | No |
| A panel (native or WebView) | Contribution | `ui` | No |
| Read project files (search, lint, AI context) | Capability | `permissions.workspace: "read"` | **Yes** |
| Change project files (format, refactor, AI edits) | Capability | `permissions.workspace: "readwrite"` | **Yes** |
| Internet (AI APIs, updates) | Capability | `permissions.network` | **Yes** |
| Semantic highlighting (understands types, e.g. for JS) | Capability *(planned)* | `editor.read` for those languages + `editor.decorate` | **Yes** — it reads your code |
| Open files, see the active file and selection, choose files | Capability | `permissions.editor: "read"` | **Yes** |
| Propose changes the user reviews as a diff (applied with undo) | Capability | `permissions.editor: "edit"` | **Yes** |
| Underlines, inline hints, git blame | Capability *(planned)* | `editor.decorate` | Shown, low risk |
| Switch theme while running (e.g. at night) | Capability *(planned)* | `appearance` | Shown, low risk |
| Run tools (node, rust-analyzer) | Capability *(planned)* | `run: ["node"]` (still sandboxed) | **Yes** |

The difference between the two highlighting rows matters: *rules*
(keywords, strings, comments) are applied by the editor and the plugin never
sees your code; *semantic* highlighting parses the code, so the plugin must
read it, and you're asked.

---

## Limits and lifecycle

| Limit                               | Default                         | What happens                                          |
| ----------------------------------- | ------------------------------- | ----------------------------------------------------- |
| Memory (physical footprint)         | 512 MB                          | Stopped, `reason: "memory"`, restarted              |
| CPU time (lifetime, `RLIMIT_CPU`) | 300 s                           | Stopped by SIGXCPU, `reason: "cpu"`, restarted      |
| Heartbeat                           | ping every 10 s, 30 s to answer | Stopped, `reason: "unresponsive"`, restarted        |
| Idle (no panel traffic)             | 5 min                           | Stopped, `reason: "idle"`; starts again on next use |
| Line length on stdout               | 1 MB                            | Stopped, `reason: "protocol"`, restarted            |
| Open files                          | 64                              | `EMFILE` inside the plugin                          |
| Priority                            | nice +10                        | The editor always wins the CPU                        |

Restarts back off 1 s, 2 s, 4 s; the third crash within 60 s disables the
plugin until it is started again explicitly (the panel's **Restart**).

Each plugin runs in its own process group: anything it spawns is stopped
with it. When the editor quits or crashes, plugin-host sees its stdin close
and stops every plugin.

---

## Logs and debugging

- **Plugin output:** `~/Library/Logs/Korupsi/plugins/<name>.log` gets the
  plugin's stderr (`eprintln!`). Follow it with
  `tail -f ~/Library/Logs/Korupsi/plugins/my-plugin.log`.
- **Panel:** in debug builds (`make run`) the WebView is inspectable:
  Safari ▸ Develop ▸ *your Mac* ▸ the plugin page. Enable the Develop menu
  in Safari ▸ Settings ▸ Advanced.
- **Without the editor:** drive plugin-host by hand:

  ```sh
  cargo build -p plugin-host -p my-plugin
  target/debug/plugin-host --log-dir /tmp/plugin-logs
  {"type":"spawn","plugin":{"name":"my-plugin","entry":"/abs/path/target/debug/my-plugin"}}
  {"type":"ui:event","plugin":"my-plugin","params":{"type":"button:clicked"}}
  ```

  `plugin-host/tests/integration.rs` shows the same thing as tests.
- **plugin-host location:** the editor looks for `KORUPSI_PLUGIN_HOST`, then
  next to its own executable, then `target/{release,debug}/plugin-host` in a
  parent folder (so `make run` in this repo finds it).

---

## Troubleshooting

| Symptom                                        | Fix                                                                                                                                       |
| ---------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Panel says **No Plugins Installed**      | The folder isn't in the Plugins folder, `plugin.json` is invalid, or `entry` isn't executable. Check the log for `Plugin skipped:`. |
| **plugin-host not found** banner         | Run `make rust`, or set `KORUPSI_PLUGIN_HOST`.                                                                                        |
| **couldn't start**                       | Wrong `entry`, missing `chmod +x`, wrong architecture, or quarantine (`xattr -dr com.apple.quarantine`).                            |
| Panel shows but nothing answers                | Check the plugin log; make sure it handles your `type` and writes nothing else to stdout.                                               |
| **stopped responding and is restarting** | A handler blocked > 30 s. Move the work to a thread.                                                                                      |
| **quit unexpectedly several times**      | It crashes on start or on the first message; see the log, fix, click **Restart**.                                                   |

---

## Harness Extensions (`agent-runtime/src/ext.rs`)

Beyond editor UI plugins, Makelar Code's Direct API harness supports hot-reloadable **Harness Extensions** discovered from `<workspace>/.korupsi/extensions/<name>/` and `~/.korupsi/extensions/<name>/` (reload live with `/reload`, no Rust recompile required).

### Manifest (`extension.json`)
```json
{
  "name": "my-extension",
  "version": "0.1.0",
  "description": "Adds custom tools, lifecycle hooks, compaction, or a Docker/E2B sandbox provider",
  "command": "python3",
  "args": ["-u", "ext.py"],
  "capabilities": ["tools", "hooks", "compactor", "sandbox"]
}
```

### JSON-RPC 2.0 Stdio Protocol
1. **`initialize`** → returns `{ "tools": [{ "name", "description", "parameters" }], "hooks": ["before_prompt" | "before_tool"], "sandbox": bool, "compactor": bool }`
2. **`tool/call`** (`{ "name", "arguments", "cwd" }`) → returns `{ "output": "...", "isError": false }`
3. **`event/dispatch`** (`{ "event", "payload" }`) → returns `{ "decision": "allow" | "deny", "reason"?, "modified"?, "injectContext"? }`
4. **`sandbox/exec`** (`{ "command", "cwd", "timeoutSecs" }`) → returns `{ "exitCode": 0, "output": "..." }`
5. **`compact/summarize`** (`{ "messages": [...] }`) → returns `{ "summary": "..." }`

### Reference Examples

#### 1. Custom Tool Extension (`sqlite_query`)
Place `extension.json` + `ext.py` in `.korupsi/extensions/sqlite-query/`, then run `/reload`:
```python
import json, sqlite3, sys
for line in sys.stdin:
    req = json.loads(line)
    mid, m, p = req.get("id"), req.get("method"), req.get("params", {})
    if m == "initialize":
        res = {"tools": [{"name": "sqlite_query", "description": "Run read-only SQL", "parameters": {"type": "object", "properties": {"db": {"type": "string"}, "sql": {"type": "string"}}, "required": ["db", "sql"]}}]}
    elif m == "tool/call":
        con = sqlite3.connect(f"file:{p['arguments']['db']}?mode=ro", uri=True)
        rows = con.execute(p["arguments"]["sql"]).fetchall()
        res = {"output": json.dumps(rows), "isError": False}
    else:
        res = {}
    print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}), flush=True)
```

#### 2. Swappable Docker Sandbox Provider (`docker-sandbox`)
Place `extension.json` (`"capabilities": ["sandbox"]`) + `ext.py` in `.korupsi/extensions/docker-sandbox/`:
```python
import json, subprocess, sys
for line in sys.stdin:
    req = json.loads(line)
    mid, m, p = req.get("id"), req.get("method"), req.get("params", {})
    if m == "initialize":
        res = {"sandbox": True}
    elif m == "sandbox/exec":
        proc = subprocess.run(
            ["docker", "run", "--rm", "--network=none", "-v", f"{p['cwd']}:/work", "-w", "/work", "alpine:3.20", "sh", "-c", p["command"]],
            capture_output=True, text=True, timeout=p.get("timeoutSecs", 60)
        )
        res = {"exitCode": proc.returncode, "output": proc.stdout + proc.stderr}
    else:
        res = {}
    print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}), flush=True)
```
