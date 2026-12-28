#!/usr/bin/env node
// Korupsi mobile bridge: runs on the Mac, prints a QR the phone scans, then
// relays Claude Code (stream-json) and shell commands over a LAN WebSocket.
//
//   node src/server.js [--port 8787] [--cwd ~/project] [--permission-mode acceptEdits]

import { execFile, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import qrcode from "qrcode-terminal";
import { WebSocketServer } from "ws";

const args = parseArgs(process.argv.slice(2));
const PORT = Number(args.port ?? process.env.KORUPSI_BRIDGE_PORT ?? 8787);
const PERMISSION_MODE = args["permission-mode"] ?? process.env.KORUPSI_PERMISSION_MODE ?? "acceptEdits";
const TOKEN = process.env.KORUPSI_BRIDGE_TOKEN ?? crypto.randomBytes(18).toString("base64url");
let defaultCwd = path.resolve(expandHome(args.cwd ?? process.cwd()));

const claudeBinary = findClaude();

// ---------------------------------------------------------------- server

const wss = new WebSocketServer({ port: PORT, host: "0.0.0.0", maxPayload: 8 * 1024 * 1024 });

wss.on("connection", (ws, req) => {
  const url = new URL(req.url ?? "/", "http://x");
  if (!safeEqual(url.searchParams.get("token") ?? "", TOKEN)) {
    ws.close(4001, "bad token");
    return;
  }
  const peer = req.socket.remoteAddress;
  log(`phone connected from ${peer}`);
  const session = new Session(ws);
  ws.on("message", (raw) => session.handle(raw.toString()));
  ws.on("close", () => {
    log(`phone ${peer} disconnected`);
    session.dispose();
  });
});

wss.on("listening", () => {
  const host = lanAddress();
  const pairUrl = `korupsi://pair?host=${host}&port=${PORT}&token=${TOKEN}&name=${encodeURIComponent(os.hostname())}`;
  console.log("\n  Korupsi Mobile bridge\n");
  console.log(`  Folder   ${defaultCwd}`);
  console.log(`  Claude   ${claudeBinary ?? "not found (set CLAUDE_BIN)"}`);
  console.log(`  Address  ws://${host}:${PORT}\n`);
  console.log("  Scan with Korupsi Mobile (phone on the same Wi-Fi):\n");
  qrcode.generate(pairUrl, { small: true });
  console.log(`\n  Or enter manually: ${pairUrl}\n`);
});

// ---------------------------------------------------------------- session

class Session {
  constructor(ws) {
    this.ws = ws;
    this.cwd = defaultCwd;
    this.claude = null; // persistent `claude -p` process, one per connection
    this.claudeSessionId = null;
    this.execs = new Map();
    this.send({ type: "welcome", hostname: os.hostname(), cwd: this.cwd, home: os.homedir(), claude: Boolean(claudeBinary), permissionMode: PERMISSION_MODE, widgets: loadWidgets() });
    // Agent-made Home Screen widgets go out again when they change.
    this.onWidgets = () => this.send({ type: "widgets", widgets: loadWidgets() });
    fs.watchFile(WIDGETS_FILE, { interval: 2000 }, this.onWidgets);
  }

  send(msg) {
    if (this.ws.readyState === this.ws.OPEN) this.ws.send(JSON.stringify(msg));
  }

  handle(raw) {
    let msg;
    try {
      msg = JSON.parse(raw);
    } catch {
      return this.send({ type: "error", message: "Invalid JSON" });
    }
    try {
      switch (msg.type) {
        case "chat": return this.chat(String(msg.text ?? ""));
        case "interrupt": return this.interrupt();
        case "newChat": return this.stopClaude(true);
        case "exec": return this.exec(String(msg.id), String(msg.command ?? ""));
        case "kill": return this.execs.get(String(msg.id))?.kill("SIGINT");
        case "setCwd": return this.setCwd(String(msg.cwd ?? ""));
        case "listDir": return this.listDir(msg.path ? String(msg.path) : this.cwd);
        case "listPrs": return this.listPrs();
        case "prDetail": return this.prDetail(Number(msg.number));
        case "prReview": return this.prReview(Number(msg.number), String(msg.action ?? ""), String(msg.body ?? ""));
        case "ping": return this.send({ type: "pong" });
        default: return this.send({ type: "error", message: `Unknown message ${msg.type}` });
      }
    } catch (err) {
      this.send({ type: "error", message: String(err?.message ?? err) });
    }
  }

  // Claude Code ------------------------------------------------------

  chat(text) {
    if (!text.trim()) return;
    if (!claudeBinary) return this.send({ type: "error", message: "Claude Code is not installed on this Mac." });
    if (!this.claude) this.startClaude();
    const line = { type: "user", message: { role: "user", content: [{ type: "text", text }] } };
    this.claude.stdin.write(JSON.stringify(line) + "\n");
    this.send({ type: "busy", busy: true });
  }

  startClaude() {
    const argv = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--permission-mode", PERMISSION_MODE];
    if (this.claudeSessionId) argv.push("--resume", this.claudeSessionId);
    const child = spawn(claudeBinary, argv, { cwd: this.cwd, env: process.env, stdio: ["pipe", "pipe", "pipe"] });
    this.claude = child;
    let buf = "";
    child.stdout.on("data", (chunk) => {
      buf += chunk;
      let nl;
      while ((nl = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line) continue;
        let event;
        try {
          event = JSON.parse(line);
        } catch {
          continue;
        }
        if (event.session_id) this.claudeSessionId = event.session_id;
        this.send({ type: "claude", event });
        if (event.type === "result") this.send({ type: "busy", busy: false });
      }
    });
    child.stderr.on("data", (d) => log(`claude: ${d.toString().trim()}`));
    child.on("exit", (code) => {
      if (this.claude === child) this.claude = null;
      this.send({ type: "busy", busy: false });
      if (code) this.send({ type: "error", message: `Claude exited (${code})` });
    });
  }

  interrupt() {
    // stream-json has no portable cancel; SIGINT ends the turn and the next
    // message resumes the same session with --resume.
    this.claude?.kill("SIGINT");
  }

  stopClaude(forget) {
    this.claude?.kill("SIGTERM");
    this.claude = null;
    if (forget) this.claudeSessionId = null;
    this.send({ type: "busy", busy: false });
  }

  // Shell -------------------------------------------------------------

  exec(id, command) {
    if (!command.trim()) return;
    const shell = process.env.SHELL || "/bin/zsh";
    const child = spawn(shell, ["-lc", command], { cwd: this.cwd, env: { ...process.env, TERM: "dumb" } });
    this.execs.set(id, child);
    const forward = (stream) => (d) => this.send({ type: "execOutput", id, stream, data: d.toString() });
    child.stdout.on("data", forward("stdout"));
    child.stderr.on("data", forward("stderr"));
    child.on("error", (err) => this.send({ type: "execOutput", id, stream: "stderr", data: String(err.message) }));
    child.on("close", (code, signal) => {
      this.execs.delete(id);
      this.send({ type: "execExit", id, code, signal });
    });
  }

  // Files -------------------------------------------------------------

  setCwd(dir) {
    const next = path.resolve(this.cwd, expandHome(dir));
    if (!fs.statSync(next).isDirectory()) throw new Error(`${next} is not a folder`);
    this.cwd = next;
    this.stopClaude(true); // a new folder is a new conversation
    this.send({ type: "cwd", cwd: this.cwd });
  }

  listDir(dir) {
    const target = path.resolve(this.cwd, expandHome(dir));
    const entries = fs
      .readdirSync(target, { withFileTypes: true })
      .filter((e) => !e.name.startsWith("."))
      .map((e) => ({ name: e.name, dir: e.isDirectory() }))
      .sort((a, b) => Number(b.dir) - Number(a.dir) || a.name.localeCompare(b.name));
    this.send({ type: "dir", path: target, parent: path.dirname(target), entries });
  }

  // Pull requests, through `gh` as phone/src/pr.rs ----------

  async listPrs() {
    try {
      const raw = await gh(this.cwd, ["pr", "list", "--state", "open", "--limit", "30", "--json", "number,title,author,isDraft,headRefName,baseRefName,additions,deletions,reviewDecision,url,updatedAt"]);
      this.send({ type: "prs", prs: JSON.parse(raw).map(prRow) });
    } catch (err) {
      this.send({ type: "prs", prs: [], error: String(err.message ?? err) });
    }
  }

  async prDetail(number) {
    try {
      const view = JSON.parse(await gh(this.cwd, ["pr", "view", String(number), "--json", "number,title,body,author,isDraft,headRefName,baseRefName,additions,deletions,reviewDecision,url,statusCheckRollup,mergeable"]));
      const diff = await gh(this.cwd, ["pr", "diff", String(number), "--color", "never"]);
      this.send({ type: "prDetail", pr: { ...prRow(view), number, body: view.body ?? "", mergeable: view.mergeable ?? "", checks: prChecks(view.statusCheckRollup), files: splitDiff(diff) } });
    } catch (err) {
      this.send({ type: "prDetail", number, error: String(err.message ?? err) });
    }
  }

  async prReview(number, action, body) {
    const flag = { approve: "--approve", request_changes: "--request-changes", comment: "--comment" }[action];
    const reply = (ok, error) => this.send({ type: "prReviewed", number, action, ok, ...(error ? { error } : {}) });
    if (!flag) return reply(false, `Unknown review action ${action}`);
    if (!body.trim() && action !== "approve") return reply(false, "Write what should change (or a comment) first.");
    try {
      await gh(this.cwd, ["pr", "review", String(number), flag, ...(body.trim() ? ["--body", body.trim()] : [])]);
      reply(true);
    } catch (err) {
      reply(false, String(err.message ?? err));
    }
  }

  dispose() {
    fs.unwatchFile(WIDGETS_FILE, this.onWidgets);
    this.claude?.kill("SIGTERM");
    for (const child of this.execs.values()) child.kill("SIGTERM");
  }
}

// ---------------------------------------------------------------- helpers

const WIDGETS_FILE = path.join(os.homedir(), ".korupsi/phone/widgets.json");

function loadWidgets() {
  try {
    return JSON.parse(fs.readFileSync(WIDGETS_FILE, "utf8")).widgets ?? [];
  } catch {
    return [];
  }
}

// Runs `gh` through the login shell (so Homebrew's PATH applies); stdout or a short error.
function gh(cwd, args) {
  const shell = process.env.SHELL || "/bin/zsh";
  const quoted = args.map((a) => `'${a.replaceAll("'", "'\\''")}'`).join(" ");
  return new Promise((resolve, reject) => {
    execFile(shell, ["-lc", `gh ${quoted}`], { cwd, maxBuffer: 32 * 1024 * 1024 }, (err, stdout, stderr) => {
      if (!err) return resolve(stdout);
      const e = String(stderr).trim();
      if (/command not found|not found: gh/.test(e)) return reject(new Error("The GitHub CLI (gh) isn't installed on this computer. Install it and run gh auth login."));
      if (e.includes("gh auth login")) return reject(new Error("gh isn't signed in on this computer. Run gh auth login there."));
      if (/not a git repository|no git remotes/.test(e)) return reject(new Error("This folder isn't a GitHub repository."));
      reject(new Error(e.split("\n").pop() || `gh failed (${err.code})`));
    });
  });
}

function prRow(pr) {
  return {
    number: pr.number, title: pr.title, author: pr.author?.login, draft: Boolean(pr.isDraft),
    head: pr.headRefName, base: pr.baseRefName, added: pr.additions ?? 0, removed: pr.deletions ?? 0,
    decision: pr.reviewDecision ?? "", url: pr.url, updatedAt: pr.updatedAt,
  };
}

function prChecks(rollup) {
  return (rollup ?? []).map((c) => {
    const conclusion = String(c.conclusion ?? c.state ?? "").toUpperCase();
    const state = ["SUCCESS", "NEUTRAL"].includes(conclusion) ? "pass"
      : ["FAILURE", "ERROR", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"].includes(conclusion) ? "fail"
      : ["SKIPPED", "STALE"].includes(conclusion) ? "skip"
      : String(c.status ?? "").toUpperCase() === "COMPLETED" ? "pass" : "pending";
    return { name: c.name ?? c.context ?? "check", state };
  });
}

// A unified diff, one patch per file, hunks only; long ones cut like the Rust bridge.
function splitDiff(diff) {
  const MAX_DIFF = 400 * 1024, MAX_FILE_PATCH = 60 * 1024;
  const cut = diff.length > MAX_DIFF;
  const files = [];
  let cur = null;
  const flush = () => {
    if (!cur) return;
    const lines = cur.patch.split("\n");
    files.push({
      path: cur.path,
      added: lines.filter((l) => l.startsWith("+") && !l.startsWith("+++")).length,
      removed: lines.filter((l) => l.startsWith("-") && !l.startsWith("---")).length,
      patch: cur.patch.slice(0, MAX_FILE_PATCH),
      truncated: cur.patch.length > MAX_FILE_PATCH,
    });
  };
  for (const line of diff.slice(0, MAX_DIFF).split(/(?<=\n)/)) {
    if (line.startsWith("diff --git ")) {
      flush();
      const rest = line.slice(11).trimEnd();
      const at = rest.lastIndexOf(" b/");
      cur = { path: at >= 0 ? rest.slice(at + 3) : rest, patch: "" };
    } else if (cur && (cur.patch || line.startsWith("@@") || line.startsWith("Binary"))) {
      cur.patch += line;
    }
  }
  flush();
  if (cut) files.push({ path: "…", added: 0, removed: 0, patch: "The diff is too long for the phone; the rest is on the computer.", truncated: true });
  return files;
}

function findClaude() {
  const candidates = [
    process.env.CLAUDE_BIN,
    ...(process.env.PATH ?? "").split(":").map((d) => path.join(d, "claude")),
    path.join(os.homedir(), "Library/Application Support/Korupsi/plugins/makelar-code/bin/claude"),
    path.join(os.homedir(), ".claude/local/claude"),
    "/opt/homebrew/bin/claude",
    "/usr/local/bin/claude",
  ];
  return candidates.find((p) => p && fs.existsSync(p)) ?? null;
}

function lanAddress() {
  const ifaces = os.networkInterfaces();
  // Prefer Wi-Fi/Ethernet (en*) over VPN tunnels and bridges.
  const all = Object.entries(ifaces).flatMap(([name, list]) => (list ?? []).map((i) => ({ name, ...i })));
  const v4 = all.filter((i) => i.family === "IPv4" && !i.internal);
  return (v4.find((i) => i.name.startsWith("en")) ?? v4[0])?.address ?? "127.0.0.1";
}

function safeEqual(a, b) {
  const x = Buffer.from(a);
  const y = Buffer.from(b);
  return x.length === y.length && crypto.timingSafeEqual(x, y);
}

function expandHome(p) {
  return p.startsWith("~") ? path.join(os.homedir(), p.slice(1)) : p;
}

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    if (argv[i].startsWith("--")) out[argv[i].slice(2)] = argv[i + 1]?.startsWith("--") ? true : argv[++i];
  }
  return out;
}

function log(s) {
  console.log(`  [${new Date().toLocaleTimeString()}] ${s}`);
}
