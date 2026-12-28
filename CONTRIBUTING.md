# Contributing to Korupsi

Thanks for helping. Bug reports, fixes, language plugins, themes and new
plugins are all welcome. This page tells you where things are, how to work
on them, and what makes a pull request easy to accept.

- [Before you start](#before-you-start)
- [Set up](#set-up)
- [Where to change what](#where-to-change-what)
- [Testing](#testing)
- [Pull requests](#pull-requests)
- [Code from elsewhere](#code-from-elsewhere)
- [License](#license)

## Before you start

- **Small fixes** (a bug, a typo, a grammar): open the pull request
  directly.
- **Anything bigger** (a feature, a new engine, a change to the plugin
  protocol or to how files are stored): open an issue first so we can agree
  on the approach before you spend time on it.
- **First time?** Look for issues labelled `good first issue`. A new
  language plugin or theme is also a good start: they are data files, no
  Rust needed.
- **Questions** go in GitHub Discussions or an issue.
- **Security issues** never go in a public issue: see [SECURITY.md](SECURITY.md).

## Set up

Follow [Requirements](README.md#requirements) in the README (Rust stable;
on Linux, the libraries listed there). Then:

```sh
make run     # the desktop app, with the bundled language plugins
make test    # cargo test --workspace
```

Plugins are separate packages. `make install-plugin NAME=makelar-code`
builds one and installs it into your Korupsi; reopen its panel (or restart
the app) to load the new build. Makelar Code's own agent also needs
Node.js, npm and Bun (`make makelar`).

The workspace is large: on a machine with little memory, limit cargo's
parallel jobs, e.g. `CARGO_BUILD_JOBS=4 make test`.

## Where to change what

| I want to… | Look in |
|---|---|
| Fix the editor itself: text, cursor, search, folding, terminal | `rust-core/` |
| Change the window: sidebar, tabs, Settings, Lock In and Vibe | `apps/desktop/` (`ui/app.slint` and `src/`) |
| Add or fix a language (highlighting, folding, Jump to Definition) | `plugins/languages/<lang>`, see [Languages](docs/plugins.md#languages) |
| Add a theme | `examples/*-theme`, see [Themes](docs/plugins.md#themes) |
| Write a plugin | `examples/` and `plugin-sdk/`, see the [plugin guide](docs/plugins.md) |
| Change the coding-agent panel | `plugins/makelar-code/` |
| Add or fix an AI engine | `agent-runtime/` (Codex, ACP CLIs, API models), `agent-backends/` (Makelar, Grok Build), `antigravity/` |
| Change the multi-agent bots | `plugins/korupsi-bot/` |
| Language servers, debuggers, git | `lsp/`, `dap/`, `git/` |
| The plugin process, its sandbox and limits | `plugin-host/`, `plugin-client/` |
| Isolation Mode (agents in a container) | `isolation/` |
| The mobile app and its pairing | `apps/mobile/`, `apps/mobile-bridge/`, `phone/` |
| Build, packaging and release | `scripts/`, `Makefile`, `.github/workflows/` |

## Testing

Run the tests of every crate you touched, and `make test` before a big
change:

```sh
cargo test -p korupsi-desktop    # one crate
make test                        # everything
```

- **Desktop app**: `apps/desktop/src/ui_tests.rs` builds the real window on
  Slint's testing backend (no screen needed) and checks what clicks and
  menu items do. Add a test there for a UI behavior you change.
- **Agent panels**: Makelar Code replays recorded agent sessions
  (`plugins/makelar-code/tests/fixtures`) and compares the panel with
  `tests/snapshots`. Re-recording them with
  `scripts/record-claude-fixtures.sh` talks to the real model, so it uses
  your own Claude account; you rarely need to.
- **Platforms**: CI runs the tests on macOS, Linux and Windows. Some tests
  start real shells and only run on macOS and Linux. If you change
  platform-specific code (paths, processes, the sandbox), say which systems
  you tried it on.
- **In the app**: tests don't catch everything. For a UI change, try it in
  `make run` (and, for a plugin, after `make install-plugin`).

## Pull requests

Keep a pull request to one topic: small ones get reviewed sooner. The
checklist in the pull request template covers what we look for:

- the tests of the crates you touched pass, and new behavior has a test;
- UI changes come with a screenshot or a short recording;
- the code matches what's around it: naming, comment style, idioms;
- no API keys, tokens or personal data, including in tests and fixtures.

**Please don't** reformat files you aren't otherwise changing (there is no
project-wide `rustfmt` config yet), mix a refactor with a fix, or add a
dependency without saying why it's needed.

**Commit messages**: a short summary in the imperative ("Fix …", "Add …"),
then, if needed, a paragraph on what changed and why.

**Review**: a maintainer looks at new pull requests within a week or so.
If we ask for changes and don't hear back for a few weeks, we may close the
pull request; you're welcome to reopen it.

## Code from elsewhere

Only contribute code you wrote yourself or that you're allowed to
contribute. If a change copies or adapts code, prompts or other text from
another project, say so in the pull request and make sure its license is
compatible with Apache-2.0; its notice then goes in [NOTICE](NOTICE).

## License

Korupsi is licensed under the [Apache License 2.0](LICENSE). By submitting a
contribution you agree that it is licensed under the same terms (section 5
of the license); no separate agreement is needed.
