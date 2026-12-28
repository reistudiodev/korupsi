# ai-agent

Third-party agent harnesses and the benchmark used to choose between them.
The Korupsi-side client lives in `agent-backends` (used by `plugins/makelar-code`).

- Pi v1.4.0 (MIT) is not kept in this repo: `scripts/fetch-pi.sh` clones it
  into `.cache/pi` and applies `patches/pi/` (see `patches/pi/PATCHES.md`).
  Build: `make makelar` (fetches, builds, compiles the `makelar` binary).
  Talks JSONL RPC: `node packages/coding-agent/dist/cli.js --mode rpc`.
- `grok/` (gitignored, local only): Grok Build (Apache-2.0) source, kept as
  a reference. See `grok/PATCHES.md`. The panel runs the pinned
  release at `ai-agent/bin/grok` (gitignored), chosen on the Welcome screen.
  Talks ACP: `grok agent stdio`.
- `licenses/grok/`: Grok Build's LICENSE and THIRD-PARTY-NOTICES at
  `SOURCE_REV`, shipped with the binary by `plugins/makelar-code/bundle.sh`.
- `extensions/korupsi-approval.ts`: the approval gate the panel loads into Pi.
- `bench/`: the benchmark that measures each token-saving layer.

## Benchmark

`make bench ARGS="--label baseline --runs 3"` runs Pi on every task with the
same client the panel uses (`agent-backends/src/bin/korupsi-bench.rs`).
It makes real API calls, so it costs money. The key comes from
`DEEPSEEK_API_KEY` or Makelar Code (Keychain). Other flags:
`--model`, `--thinking`, `--only <task-id>` (repeatable), `--tasks`, `--out`.

A task is a folder in `bench/tasks/` with a `task.json`:

```json
{
  "id": "rust-inclusive-sum",
  "language": "rust",
  "kind": "bugfix",
  "prompt": "The tests in this crate fail. Find the bug in src/lib.rs and fix it.",
  "fixture": "fixture",
  "check": "git diff --quiet HEAD -- tests && cargo test --quiet",
  "timeoutSecs": 300
}
```

- `fixture` is a folder next to `task.json`, copied fresh for each run. For a
  real repo use `"repo": "<path or url>"` and `"commit": "<sha>"` instead.
- `setup` (optional) runs before Pi starts.
- `check` decides pass or fail by its exit code. Make it fail when the tests
  themselves were edited (`git diff --quiet HEAD -- <tests>`).
- `solution/` holds the reference fix (files copied over the fixture). Pi
  never sees it: only `fixture/` is copied into the run's workspace.

`korupsi-bench --verify` (no model calls) checks every task: `check` must
fail on the untouched fixture and pass with `solution/` applied. Run it after
adding or changing a task.

Each run writes to `bench/results/<date>-<label>/`: `runs.jsonl` (one line
per run), `summary.md` (success rate, cost per successful task, cache hit,
time, tool calls), `meta.json` (model, Pi version, Korupsi commit), and per
run the `.diff` Pi made and the `.check.log`.
