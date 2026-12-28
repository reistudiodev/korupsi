<p align="center">
  <img src="assets/brand/korupsi-lockup-horizontal.svg" alt="Korupsi" width="360">
</p>

# Korupsi

A code editor for macOS, Linux and Windows, written in Rust with a
[Slint](https://slint.dev) UI. The core (text buffer, search, syntax
structure, terminal emulation) is a Rust library; everything language- or
AI-specific comes from plugins: syntax highlighting, folding and Jump to
Definition from data-only language plugins, coding agents (Makelar Code,
Korupsi Bot) from plugins that run in a sandbox.

The app opens in one of two modes: **Lock In**, a classic editor with a file
tree, tabs and terminal, and **Vibe**, a chat-first window where the agent
works on a folder and you review its diffs.

## Requirements

- Rust stable via [rustup](https://rustup.rs)
- macOS 12+, Linux (x86_64 or arm64) or Windows 10/11 (x86_64 or arm64)
- Linux only, the libraries Slint and the window system need:

  ```sh
  sudo apt-get install libfontconfig1-dev libxkbcommon-dev libwayland-dev \
      libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev
  ```

Only for some tasks:

| Tool                                                       | Needed for                                     |
| ---------------------------------------------------------- | ---------------------------------------------- |
| Node.js + npm, [Bun](https://bun.sh), git                  | Building Makelar, Makelar Code's agent (`make makelar`) |
| `cargo-about` (`cargo install cargo-about --features cli`) | Collecting third-party licenses for a release  |

## Run it

```sh
git clone https://github.com/reistudiodev/korupsi.git && cd korupsi
make run       # cargo run -p korupsi-desktop
```

`make run` picks up the language plugins from `plugins/languages/` on its
own, so highlighting, folding and Jump to Definition work without
installing anything.

## Build the app

```sh
make app                                # macOS: dist/Korupsi Editor.app and a DMG
./scripts/build-desktop-package.sh      # Linux .tar.gz / Windows .zip (Git Bash)
```

Without `SIGN_IDENTITY` the macOS app is signed ad hoc: it runs on the Mac
that built it; elsewhere, open it the first time with right-click ▸ Open.
Language plugins are bundled with the app.

## Plugins

Each plugin is its own package (`.korupsiplugin`, a zip of the plugin
folder). The app builds none of them.

| Plugin       | Folder                                             | What it is                                                                  |
| ------------ | -------------------------------------------------- | --------------------------------------------------------------------------- |
| Makelar Code | `plugins/makelar-code`                             | Unified coding agent panel (Makelar, Claude Code, Grok Build, Antigravity…) |
| Korupsi Bot     | `plugins/korupsi-bot`                                 | Local-first multi-agent roster, delegation, skills and `team.md` playbooks  |
| Languages    | `plugins/languages/<lang>`                         | Highlighting, folding, Jump to Definition                                   |
| Others       | `plugins/image-viewer`, `plugins/spreadsheet-reader` | Viewers for images and spreadsheets                                       |
| Themes       | `plugins/neubrutalism-theme`, `examples/*-theme`   | Color themes                                                                |

```sh
make plugins                            # every plugin → dist/plugins/*.korupsiplugin
make plugin NAME=makelar-code           # one plugin
make plugin NAME=languages/rust
make install-plugin NAME=makelar-code   # build and install it directly (development)
```

Install a package with the **+** in Korupsi's Plugins sidebar.

- **Makelar Code** runs Claude Code (the `claude` CLI; sign in the way it
  normally asks you to) and other engines, and can bundle Makelar, a
  rebranded build of [Pi](https://github.com/earendil-works/pi).
  `make makelar` fetches the pinned Pi release into `.cache/pi`, applies
  `ai-agent/patches/pi/` and compiles it. Provider API keys are stored in the system keychain.
- **Korupsi Bot** runs a multi-agent roster on the CLIs you have installed
  (Claude Code, Codex CLI, Grok Build, Antigravity, or a custom CLI).

Writing a plugin (manifest, permissions, sandbox, panels, editor API, themes,
language grammars) is documented in [docs/plugins.md](docs/plugins.md);
`examples/` has small plugins to start from.

## Tests

```sh
make test      # cargo test --workspace
```

Some tests start real shells on a pseudoterminal; they need no window
server interaction.

## Repository layout

| Path                      | Contents                                                                              |
| ------------------------- | ------------------------------------------------------------------------------------- |
| `apps/desktop/`           | The desktop app (Slint UI)                                                            |
| `apps/mobile/`            | Korupsi Mobile, an Expo app that pairs with the desktop over the local network        |
| `apps/mobile-bridge/`     | The desktop side of the mobile pairing                                                |
| `rust-core/`              | Editor core: rope buffers, search, syntax (folding, definitions), terminal            |
| `lsp/`, `dap/`, `git/`    | Language Server and Debug Adapter clients, git integration                            |
| `plugin-host/`            | Process that starts plugins in a sandbox and relays messages                          |
| `plugin-client/`, `plugin-sdk/` | The app's side of the plugin protocol, and the SDK for writing plugins in Rust  |
| `agent-runtime/`          | Shared multi-engine agent runtime                                                     |
| `agent-backends/`         | Makelar (Pi) over RPC and Grok Build over ACP, keys and settings                      |
| `antigravity/`            | Google Antigravity's `agy` CLI as an engine for Makelar Code and Korupsi Bot          |
| `makelar-daemon/`         | Headless daemon: ACP server, local web UI, JSONL RPC, `/share` export                 |
| `isolation/`              | Isolation mode: running agents on untrusted workspaces in a sandbox                   |
| `vault/`, `browser/`, `phone/` | Secret storage, the live browser panel, phone pairing                            |
| `plugins/`                | First-party plugins                                                                   |
| `examples/`               | Example plugins and themes                                                            |
| `ai-agent/`               | Makelar's patches, extensions and tools, and the agent benchmark                      |
| `scripts/`                | Build, packaging and release scripts behind the Makefile                              |
| `docs/`                   | The plugin guide                                                                      |

## Environment variables

| Variable                      | Effect                                                        |
| ----------------------------- | ------------------------------------------------------------- |
| `KORUPSI_PLUGINS_DIR`         | Use another folder for installed plugins                      |
| `KORUPSI_BUNDLED_PLUGINS_DIR` | Load bundled language plugins from this folder                |
| `KORUPSI_PLUGIN_HOST`         | Path to a `plugin-host` binary                                |
| `KORUPSI_CLAUDE`              | Path to the `claude` CLI for Makelar Code / Korupsi Bot          |
| `KORUPSI_CODEX`               | Path to the `codex` CLI for Korupsi Bot                          |
| `KORUPSI_MAKELAR`             | Path to the `makelar` binary                                  |
| `KORUPSI_BOT_HOME`           | Override Korupsi Bot's shared local data folder                  |

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Please report security issues
privately, as described in [SECURITY.md](SECURITY.md).

## License

Copyright 2026 PT Cipta Inovasi Teknologi Solusi. Korupsi is licensed
under the [Apache License 2.0](LICENSE); see also [NOTICE](NOTICE).

Third-party licenses (Rust crates, Pi and its npm dependencies) are
collected into `THIRD_PARTY_LICENSES/` by `scripts/gen-licenses.sh`
when building a release.
