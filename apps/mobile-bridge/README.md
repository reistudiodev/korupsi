# Korupsi mobile bridge

Runs on the Mac. Prints a pairing QR for Korupsi Mobile and relays, over a LAN WebSocket:

- Claude Code (`claude -p --input-format stream-json --output-format stream-json`), one process per phone, resumed with `--resume`
- shell commands (`$SHELL -lc`) in the working folder
- folder listing / changing the working folder
- open pull requests (list, checks + diff, review) through `gh`, and agent-made Home Screen widgets

Chat history and pinning need Korupsi Editor's own bridge; this one answers `Unknown message` for them.

```bash
npm install
npm start -- --cwd ~/project [--port 8787] [--permission-mode acceptEdits]
```

Claude is found via `CLAUDE_BIN`, `PATH`, then Makelar Code's own `~/Library/Application Support/Korupsi/plugins/makelar-code/bin/claude`.

Protocol (JSON per WebSocket message, connect to `ws://host:port/?token=…`):

| phone → Mac | Mac → phone |
| --- | --- |
| `chat {text}`, `interrupt`, `newChat` | `welcome`, `busy {busy}`, `claude {event}` |
| `exec {id, command}`, `kill {id}` | `execOutput {id, stream, data}`, `execExit {id, code}` |
| `listDir {path}`, `setCwd {cwd}` | `dir {path, parent, entries}`, `cwd {cwd}`, `error {message}` |
| `listPrs`, `prDetail {number}`, `prReview {number, action, body}` (via `gh`) | `prs {prs, error?}`, `prDetail {pr \| number, error}`, `prReviewed {number, ok, error?}` |
|  | `widgets {widgets}` (also in `welcome`), from `~/.korupsi/phone/widgets.json` |
