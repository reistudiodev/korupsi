# Patches to upstream Pi

Upstream: https://github.com/earendil-works/pi (MIT), pinned at tag
**v1.4.0** (commit 4a080252f). `scripts/fetch-pi.sh` clones it into
`.cache/pi` and applies the `*.patch` files next to this one. To move to a
new release, change the tag in `fetch-pi.sh` and check each patch still
applies.

Keep changes in three layers, cheapest first:
1. **Rebrand**: names and UI text.
2. **Extensions**: custom tools, RTK, code graph. No core edits.
3. **Core patches**: only when there is no other way. List each one below.

## Rebrand (Makelar)

The agent shows up as **Makelar** (Modified by Reistudio). Pi already reads
its name from `package.json`, so the rebrand is configuration, not code:

- `packages/coding-agent/package.json` (`0001-rebrand-makelar.patch`): `piConfig.name = "makelar"`,
  `piConfig.configDir = ".makelar"`. This sets the process title, the
  app name, the config folder (`~/.makelar`) and the environment
  variables (`MAKELAR_CODING_AGENT_DIR`, `MAKELAR_CODING_AGENT_SESSION_DIR`).
- `scripts/build-makelar.sh` (repo root) compiles a single `makelar`
  binary with Bun, without docs and examples that name Pi.
- What the model reads (the "operating inside pi" preamble) is rewritten
  by `ai-agent/extensions/korupsi-prompt.ts`; the panel's own text lives
  in `plugins/makelar-code` (backends in `agent-backends`).

Package names (`@earendil-works/*`) stay as they are: they are import
paths, never shown to users, and renaming them would turn every upstream
sync into a conflict.

## Core patches

None yet.
