#!/usr/bin/env bash
# Records every Claude Code fixture the panel's replay tests use
# (plugins/makelar-code/tests/fixtures). Talks to the real model, so it uses
# your Claude plan: haiku, a few short turns each.
#
#   scripts/record-claude-fixtures.sh [claude-binary] [scenario…]
set -euo pipefail
cd "$(dirname "$0")/.."

CLAUDE="${1:-$HOME/Library/Application Support/Korupsi/plugins/makelar-code/bin/claude}"
shift || true
OUT=plugins/makelar-code/tests/fixtures
record() { python3 -I scripts/record-claude-fixture.py --claude "$CLAUDE" "$@"; }
ONLY=("$@")
want() { [ ${#ONLY[@]} -eq 0 ] || [[ " ${ONLY[*]} " == *" $1 "* ]]; }

if want text-reply || want resume; then
    first=$(record --out "$OUT/text-reply.jsonl" \
        --prompt "What is 17 times 23? Reply with one short sentence and use no tools.")
    echo "$first"
    sid=$(printf '%s' "$first" | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["session_id"])')
    record --out "$OUT/resume.jsonl" --resume "$sid" --keep-workspace \
        --prompt "What number did you give me before? One sentence, no tools."
fi
want bash-always-allow && record --out "$OUT/bash-always-allow.jsonl" --answers always \
    --prompt 'Use the Bash tool to run `touch one.txt` and then, as a separate Bash call, `touch two.txt`. Then say done.'
want ask-user-question && record --out "$OUT/ask-user-question.jsonl" --answers ask:1 \
    --prompt "Use the AskUserQuestion tool to ask me one question: do I prefer tabs or spaces (options: Tabs, Spaces). Then reply with just my answer."
want plan-mode && record --out "$OUT/plan-mode.jsonl" --permission-mode plan \
    --prompt "Make a very short plan for creating a file hello.txt containing hi. When the plan is ready, call ExitPlanMode. After approval, create the file."
# No todos fixture: Claude Code 2.1.310 has no TodoWrite (ToolSearch finds none).
want subagent && record --out "$OUT/subagent.jsonl" \
    --prompt "Use the Task tool to launch a general-purpose subagent that runs ls -a with Bash in the current folder. Then tell me in one sentence what it found."
want background-task && record --out "$OUT/background-task.jsonl" \
    --prompt 'Run `sleep 3 && echo finished` with the Bash tool and run_in_background set to true. Then wait for it to finish and tell me its output.'
want queued-message && record --out "$OUT/queued-message.jsonl" \
    --prompt "Write a 150-word paragraph about rivers. Use no tools." \
    --queue "Now give that paragraph a one-line title."
want interrupt && record --out "$OUT/interrupt.jsonl" --interrupt-after 15 \
    --prompt "Count from 1 to 300 in words, one number per line. Use no tools."

# The recordings' own sessions, in ~/.claude/projects: not the user's history.
rm -rf "$HOME/.claude/projects/-private-tmp-korupsi-fixture-ws" "$HOME/.claude/projects/-tmp-korupsi-fixture-ws"
