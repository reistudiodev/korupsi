#!/usr/bin/env python3
"""Records a Claude Code stream-json fixture for the panel's replay tests.

Runs `claude` the way plugins/makelar-code/src/claude.rs does (stream-json in
and out, permission prompts over stdio), sends the prompts, answers each
permission request from --answers, and writes Claude's stdout lines to --out
with the workspace path and session id made stable.

    scripts/record-claude-fixture.py --claude <bin> --out tests/fixtures/x.jsonl \
        --prompt "Run ls with Bash" --answers allow

Answers, used in order, one per permission request (the last one repeats):
    allow            allow with the input unchanged
    always           allow and accept Claude Code's suggested rules
    deny:<message>   deny with a message
    ask:<n>          AskUserQuestion: pick option n (0-based) of every question

Other options:
    --queue <text>        sent with a uuid while the first turn runs
    --interrupt-after <n> interrupt the first turn after n stream events
    --resume <id>         resume a recorded session (the original id)
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import uuid

WORKSPACE = "/tmp/korupsi-fixture-ws"
STABLE_WS = "/tmp/ws"


def answer_for(spec, request):
    tool_input = request.get("input", {})
    if spec == "allow":
        return {"behavior": "allow", "updatedInput": tool_input}
    if spec == "always":
        return {
            "behavior": "allow",
            "updatedInput": tool_input,
            "updatedPermissions": request.get("permission_suggestions") or [],
        }
    if spec.startswith("deny:"):
        return {"behavior": "deny", "message": spec[len("deny:"):]}
    if spec.startswith("ask:"):
        pick = int(spec[len("ask:"):])
        answers = {}
        for q in tool_input.get("questions", []):
            options = q.get("options", [])
            if options:
                answers[q["question"]] = options[min(pick, len(options) - 1)]["label"]
        return {"behavior": "allow", "updatedInput": {**tool_input, "answers": answers}}
    raise SystemExit(f"unknown answer: {spec}")


def stabilize(line, ids):
    """Fixed workspace path, home and session id, so fixtures don't name this machine."""
    line = line.replace("/private" + WORKSPACE, STABLE_WS).replace(WORKSPACE, STABLE_WS)
    line = line.replace("-private-tmp-korupsi-fixture-ws", "-tmp-ws")
    line = line.replace(os.path.expanduser("~"), "/Users/user")
    for real, fake in ids.items():
        line = line.replace(real, fake)
    return scrub_init(line)


def scrub_init(line):
    """The init record lists this account's MCP connectors, plugins and
    skills: keep how many servers there are (the snapshots count them), not
    their names, and keep only Claude Code's own commands."""
    try:
        record = json.loads(line)
    except ValueError:
        return line
    if record.get("type") != "system" or record.get("subtype") not in ("init", "commands_changed"):
        return line
    if record["subtype"] == "commands_changed":
        record["commands"] = [c for c in record.get("commands") or [] if not is_installed(c)]
        return json.dumps(record, ensure_ascii=False, separators=(",", ":")) + ("\n" if line.endswith("\n") else "")
    record["mcp_servers"] = [
        {**server, "name": f"server-{i + 1}"} for i, server in enumerate(record.get("mcp_servers") or [])
    ]
    record["tools"] = [t for t in record.get("tools") or [] if not t.startswith("mcp__")]
    skills = set(record.get("skills") or [])
    record["slash_commands"] = [
        c for c in record.get("slash_commands") or [] if c not in skills and ":" not in c and not c.startswith("mcp__")
    ]
    record["skills"] = []
    record["plugins"] = []
    return json.dumps(record, ensure_ascii=False, separators=(",", ":")) + ("\n" if line.endswith("\n") else "")


def is_installed(command):
    """A skill, plugin or connector command this account added, not one of Claude Code's own."""
    names = [command.get("name", "")] + list(command.get("aliases") or [])
    return any(":" in n for n in names) or command.get("description", "").endswith("(user)")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--claude", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--prompt", action="append", required=True)
    p.add_argument("--answers", default="allow")
    p.add_argument("--model", default="haiku")
    p.add_argument("--permission-mode", default="default")
    p.add_argument("--queue")
    p.add_argument("--interrupt-after", type=int)
    p.add_argument("--resume")
    p.add_argument("--keep-workspace", action="store_true")
    p.add_argument("--timeout", type=int, default=240)
    args = p.parse_args()

    if not args.keep_workspace:
        shutil.rmtree(WORKSPACE, ignore_errors=True)
    os.makedirs(WORKSPACE, exist_ok=True)

    cmd = [
        args.claude,
        "--input-format", "stream-json",
        "--output-format", "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool", "stdio",
        "--model", args.model,
        "--permission-mode", args.permission_mode,
    ]
    if args.resume:
        cmd += ["--resume", args.resume]
    env = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDECODE") and k != "CLAUDE_CODE_ENTRYPOINT"}
    proc = subprocess.Popen(cmd, cwd=WORKSPACE, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, bufsize=1)

    def send(msg):
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()

    def user(text, with_uuid=None):
        msg = {"type": "user", "message": {"role": "user", "content": text}}
        if with_uuid:
            msg["uuid"] = with_uuid
        send(msg)

    stderr_lines = []
    threading.Thread(target=lambda: stderr_lines.extend(proc.stderr), daemon=True).start()

    answers = args.answers.split(",")
    prompts = list(args.prompt)
    lines = []
    real_session = None
    stream_events = 0
    queued = interrupted = False
    results_needed = len(prompts) + (1 if args.queue else 0)
    results = 0
    deadline = time.time() + args.timeout

    user(prompts.pop(0))
    for raw in proc.stdout:
        raw = raw.rstrip("\n")
        if not raw:
            continue
        lines.append(raw)
        try:
            msg = json.loads(raw)
        except json.JSONDecodeError:
            continue
        kind = msg.get("type")
        if kind == "system" and msg.get("subtype") == "init":
            real_session = real_session or msg.get("session_id")
        if kind == "stream_event":
            stream_events += 1
            if args.queue and not queued and stream_events >= 3:
                user(args.queue, with_uuid=str(uuid.uuid4()))
                queued = True
            if args.interrupt_after and not interrupted and stream_events >= args.interrupt_after:
                send({"type": "control_request", "request_id": "fixture-interrupt", "request": {"subtype": "interrupt"}})
                interrupted = True
        if kind == "control_request" and msg.get("request", {}).get("subtype") == "can_use_tool":
            spec = answers.pop(0) if len(answers) > 1 else answers[0]
            send({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": msg["request_id"],
                             "response": answer_for(spec, msg["request"])},
            })
        if kind == "result":
            results += 1
            if prompts:
                user(prompts.pop(0))
            elif results >= results_needed:
                break
        if time.time() > deadline:
            print("timed out", file=sys.stderr)
            break

    proc.stdin.close()
    try:
        proc.wait(timeout=15)
    except subprocess.TimeoutExpired:
        proc.kill()

    if results == 0:
        sys.stderr.write("".join(stderr_lines[-20:]))
        raise SystemExit(f"no result from claude ({len(lines)} lines)")

    ids = {}
    if real_session:
        ids[real_session] = "00000000-0000-4000-8000-000000000001"
    if args.resume:
        ids.setdefault(args.resume, "00000000-0000-4000-8000-000000000001")
    with open(args.out, "w") as f:
        for line in lines:
            f.write(stabilize(line, ids) + "\n")
    print(json.dumps({"out": args.out, "lines": len(lines), "results": results, "session_id": real_session}))


if __name__ == "__main__":
    main()
