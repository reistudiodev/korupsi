// Connection to the Korupsi bridge running on the Mac (apps/mobile-bridge).
// One module-level store; screens subscribe with useBridge().
import AsyncStorage from '@react-native-async-storage/async-storage';
import { useSyncExternalStore } from 'react';
import { AppState, Platform } from 'react-native';
import { getCachedPushToken, notifyApprovalNeeded, notifyCommandDone, notifyTurnDone } from './notifications';
import { enqueueOfflineMessage, flushOfflineQueue } from './offlineQueue';
import { applyHostTheme } from './theme';
import { saveWidgets } from './widgets';

/**
 * `host` is the Mac's IP when paired; `local` its `name.local`, which survives a new IP;
 * `ts` its Tailscale name or 100.x address, and `relay` the URL of its SSH relay
 * (`wss://…`), both of which work away from the Mac's Wi‑Fi.
 */
export type Pairing = { host: string; port: number; token: string; name: string; local?: string; ts?: string; relay?: string };

/** What this phone may do on the Mac (set there, in Connect Phone). */
export type Scope = 'full' | 'chat' | 'view';

export type ChatItem =
  | { kind: 'user'; id: string; text: string; attachments?: string[] }
  | { kind: 'assistant'; id: string; text: string; streaming?: boolean }
  | { kind: 'tool'; id: string; name: string; summary: string; result?: string; isError?: boolean }
  | { kind: 'notice'; id: string; text: string; isError?: boolean }
  | { kind: 'permission'; id: string; tool: string; input: any; answer?: 'allowed' | 'denied' | 'cancelled' };

/** A file picked on the phone, sent to the Mac as base64. */
export type Attachment = { name: string; mimeType: string; data: string; uri: string };

export const MODELS = [
  { id: 'default', label: 'Default' },
  { id: 'fable', label: 'Fable' },
  { id: 'opus', label: 'Opus' },
  { id: 'sonnet', label: 'Sonnet' },
  { id: 'haiku', label: 'Haiku' },
];

/** Labels for the modes we show; the Mac says which ones its Claude Code has. */
export const MODES: Record<string, { label: string; short: string; hint: string; icon: string }> = {
  manual: { label: 'Ask before edits', short: 'Ask', hint: 'Claude asks before every edit and command.', icon: 'hand-left-outline' },
  default: { label: 'Ask before edits', short: 'Ask', hint: 'Claude asks before every edit and command.', icon: 'hand-left-outline' },
  acceptEdits: { label: 'Edit automatically', short: 'Edit auto', hint: 'Edits apply without asking. Commands still ask.', icon: 'create-outline' },
  plan: { label: 'Plan mode', short: 'Plan', hint: 'Claude reads and plans. Nothing changes until you approve.', icon: 'list-outline' },
  auto: { label: 'Auto', short: 'Auto', hint: "Claude decides what's safe. Only risky actions ask.", icon: 'flash-outline' },
};

export type SessionSummary = {
  id: string;
  title: string;
  timestamp: number;
  messages: number;
  running?: boolean;
  waiting?: boolean;
  unread?: boolean;
  current?: boolean;
  live?: boolean;
  status?: string;
  engine?: string;
  worktree?: string;
  /** Pinned in the Mac's sidebar (set from either side). */
  pinned?: boolean;
};

export type ExecRun = { id: string; command: string; output: string; exitCode?: number | null; running: boolean };

/** An open pull request in the folder's GitHub repo (via `gh` on the Mac). */
export type PrSummary = {
  number: number;
  title: string;
  author: string;
  draft: boolean;
  head: string;
  base: string;
  added: number;
  removed: number;
  /** `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED` or empty. */
  decision: string;
  url: string;
};

export type PrCheck = { name: string; state: 'pass' | 'fail' | 'pending' | 'skip' };
export type PrFile = { path: string; added: number; removed: number; patch: string; truncated?: boolean };
export type PrDetail = PrSummary & { body: string; mergeable: string; checks: PrCheck[]; files: PrFile[] };
export type PrReviewAction = 'approve' | 'request_changes' | 'comment';

/** What the PR tab shows; `null` lists not asked for yet. */
export type PrState = {
  list: PrSummary[] | null;
  listError: string | null;
  loadingList: boolean;
  detail: PrDetail | null;
  detailError: string | null;
  loadingDetail: number | null;
  reviewing: boolean;
  reviewResult: { number: number; ok: boolean; message: string } | null;
};

export type DirListing = { path: string; parent: string; entries: { name: string; dir: boolean }[] };

type State = {
  pairing: Pairing | null;
  /** `rejected`: the Mac no longer knows this phone (its pairing was reset). */
  status: 'idle' | 'connecting' | 'connected' | 'offline' | 'rejected';
  hostname: string;
  /** The address the phone is connected through right now. */
  via: string;
  cwd: string;
  busy: boolean;
  waiting: boolean;
  statusText: string | null;
  liveSession: boolean;
  model: string;
  permissionMode: string;
  permissionModes: string[];
  sessions: SessionSummary[];
  projects: { path: string; timestamp: number }[];
  sessionId: string | null;
  chat: ChatItem[];
  /** An old chat has earlier messages than those shown (*Show more*). */
  historyMore: boolean;
  loadingMore: boolean;
  runs: ExecRun[];
  dir: DirListing | null;
  scope: Scope;
  pr: PrState;
};

const STORAGE_KEY = 'korupsi.pairing';
/** The last Mac's addresses, kept after unpairing to fill in the code form. */
const LAST_MAC_KEY = 'korupsi.lastMac';
/** The folder picked on the phone; the Mac forgets it when the socket drops. */
const CWD_KEY = 'korupsi.cwd';
/** The model and permission mode picked on the phone, put back on reconnect. */
const SETTINGS_KEY = 'korupsi.settings';
let picked: { model?: string; permissionMode?: string } = {};
/** The folder being put back after a reconnect; its `cwd` reply keeps the chat. */
let restoring: string | null = null;

export async function lastMac(): Promise<{ host: string; local?: string } | null> {
  const saved = await AsyncStorage.getItem(LAST_MAC_KEY);
  return saved ? JSON.parse(saved) : null;
}
let state: State = {
  pairing: null, status: 'idle', hostname: '', via: '', cwd: '',
  busy: false, waiting: false, statusText: null, liveSession: false,
  model: 'default', permissionMode: 'acceptEdits', permissionModes: [],
  sessions: [], projects: [], sessionId: null, chat: [], historyMore: false, loadingMore: false, runs: [], dir: null, scope: 'full',
  pr: { list: null, listError: null, loadingList: false, detail: null, detailError: null, loadingDetail: null, reviewing: false, reviewResult: null },
};
/** True when the phone just sent a message into a fresh chat and awaits desktop's live id. */
let pendingNewChat = false;
/** A desktop-live turn was seen running; survives `sessions` flipping `busy` off before the `chatSnapshot`. */
let liveTurnRunning = false;
const listeners = new Set<() => void>();
let ws: WebSocket | null = null;
let retry: ReturnType<typeof setTimeout> | null = null;
let seq = 0;
const nextId = () => `${Date.now()}-${seq++}`;

/** While replaying a saved chat, the screen redraws once at the end. */
let quiet = false;
/** How many of the saved chat's messages the Mac has sent (the next page starts before them). */
let historyCount = 0;

function set(patch: Partial<State>) {
  state = { ...state, ...patch };
  if (!quiet) listeners.forEach((l) => l());
}

/** The store outside React (the Live Activity follows it). */
export const getBridgeState = () => state;
export function subscribeBridge(l: () => void) {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

export function useBridge() {
  return useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => state,
  );
}

/** Parses the QR payload `korupsi://pair?host=…&port=…&token=…&name=…`. */
export function parsePairUrl(raw: string): Pairing | null {
  const match = raw.trim().match(/^korupsi:\/\/pair\?(.+)$/);
  if (!match) return null;
  const q: Record<string, string> = {};
  for (const part of match[1].split('&')) {
    const [k, v = ''] = part.split('=');
    q[k] = decodeURIComponent(v);
  }
  if (!q.host || !q.port || !q.token) return null;
  return { host: q.host, port: Number(q.port), token: q.token, name: q.name || q.host, local: q.local || undefined, ts: q.ts || undefined, relay: q.relay || undefined };
}

export async function restorePairing() {
  const saved = await AsyncStorage.getItem(STORAGE_KEY);
  const cwd = await AsyncStorage.getItem(CWD_KEY);
  if (cwd && !state.cwd) set({ cwd });
  picked = JSON.parse((await AsyncStorage.getItem(SETTINGS_KEY)) ?? '{}');
  if (saved) connect(JSON.parse(saved));
}

export async function pair(p: Pairing) {
  await AsyncStorage.setItem(STORAGE_KEY, JSON.stringify(p));
  set({ chat: [], runs: [], dir: null });
  connect(p);
}

export async function unpair() {
  if (state.pairing) {
    const { host, local } = state.pairing;
    await AsyncStorage.setItem(LAST_MAC_KEY, JSON.stringify({ host, local }));
  }
  await AsyncStorage.multiRemove([STORAGE_KEY, CWD_KEY, SETTINGS_KEY]);
  picked = {};
  if (retry) clearTimeout(retry);
  const old = ws;
  ws = null;
  old?.close();
  set({ pairing: null, status: 'idle', cwd: '', sessionId: null, chat: [], runs: [], dir: null, busy: false, waiting: false, statusText: null, liveSession: false });
  pendingNewChat = false;
  liveTurnRunning = false;
}

/** Failed attempts in a row; each one tries the Mac's next address. */
let failures = 0;

/** The Mac's addresses, tried in turn: its IP, `name.local`, Tailscale, then the relay. */
function routes(p: Pairing): string[] {
  const direct = [p.host, p.local, p.ts].filter((h, i, all): h is string => !!h && all.indexOf(h) === i).map((h) => `ws://${h}:${p.port}`);
  return p.relay ? [...direct, p.relay.replace(/\/+$/, '')] : direct;
}

/** What the header says it's connected through: the address's host. */
function hostOf(url: string): string {
  return url.replace(/^wss?:\/\//, '').replace(/[:/].*$/, '');
}

/** This phone's name, shown in the Mac's list of paired phones. */
function deviceName(): string {
  const c: any = Platform.constants ?? {};
  if (Platform.OS === 'ios') return c.interfaceIdiom === 'pad' ? 'iPad' : 'iPhone';
  return [c.Brand, c.Model].filter(Boolean).join(' ') || 'Android phone';
}

/** `v=2`: this app takes a token of its own when it connects with the QR's shared one. */
const clientQuery = () => `&v=2&device=${encodeURIComponent(deviceName())}`;

function connect(p: Pairing) {
  if (retry) clearTimeout(retry);
  ws?.close();
  const all = routes(p);
  const base = all[failures % all.length];
  set({ pairing: p, status: 'connecting', via: hostOf(base) });
  attach(new WebSocket(`${base}/?token=${encodeURIComponent(p.token)}${clientQuery()}`));
}

/** Makes `socket` the connection to the Mac, and retries when it drops. */
function attach(socket: WebSocket) {
  ws = socket;
  let rejected = false;
  socket.onmessage = (e) => onMessage(JSON.parse(String(e.data)));
  // The Mac answers a token it doesn't know with HTTP 401.
  socket.onerror = (e: any) => {
    if (/\b401\b/.test(String(e?.message ?? ''))) rejected = true;
  };
  socket.onclose = (e) => {
    if (ws !== socket) return; // replaced or unpaired
    if (rejected || e.code === 4001) {
      set({ status: 'rejected', busy: false, waiting: false, statusText: null, liveSession: false });
      return;
    }
    set({ status: 'offline', busy: false, waiting: false, statusText: null, liveSession: false });
    failures += 1;
    // The other addresses right away, then wait longer the longer it's gone.
    const count = state.pairing ? routes(state.pairing).length : 1;
    const delay = failures % count !== 0 ? 0 : failures < 6 * count ? 3000 : 10000;
    retry = setTimeout(() => state.pairing && connect(state.pairing), delay);
  };
}

/**
 * Pairs with the six-digit code the Mac shows. `address` is the Mac's IP or
 * `name.local`, optionally with `:port`, or its relay's URL (`wss://…`, away
 * from its Wi‑Fi). Resolves once paired.
 */
export function pairWithCode(address: string, code: string): Promise<void> {
  const relay = /^wss?:\/\//i.test(address.trim()) ? address.trim().replace(/\/+$/, '') : undefined;
  const clean = address.trim().replace(/^[a-z]+:\/\//i, '').replace(/\/.*$/, '');
  const [host, portText] = clean.split(':');
  const port = relay ? 8787 : Number(portText) || 8787;
  const base = relay ?? `ws://${host}:${port}`;
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(`${base}/?pin=${encodeURIComponent(code)}${clientQuery()}`);
    let done = false;
    let wrong = false;
    const fail = (message: string) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      socket.close();
      reject(new Error(message));
    };
    const unreachable = `Couldn't reach a Mac at ${host}. Check the address, and that both are on the same Wi‑Fi.`;
    const timer = setTimeout(() => fail(unreachable), 8000);
    socket.onerror = (e: any) => {
      if (/\b401\b/.test(String(e?.message ?? ''))) wrong = true;
    };
    socket.onclose = () => fail(wrong ? 'That code is wrong or expired. Check the code on your Mac.' : unreachable);
    socket.onmessage = (e) => {
      const msg = JSON.parse(String(e.data));
      if (msg.type !== 'paired' || done) return;
      done = true;
      clearTimeout(timer);
      // Through the relay the Mac's own address comes with the welcome.
      const p: Pairing = { host, port: msg.port ?? port, token: msg.token, name: msg.name || host, relay };
      AsyncStorage.setItem(STORAGE_KEY, JSON.stringify(p));
      failures = 0;
      if (retry) clearTimeout(retry);
      ws?.close();
      set({ pairing: p, status: 'connecting', via: host, chat: [], runs: [], dir: null });
      attach(socket); // the welcome comes next on this same socket
      resolve();
    };
  });
}

/** Keeps the saved pairing on the Mac's current addresses (its IP can change). */
function remember(address?: string, local?: string | null, ts?: string | null, relay?: string | null) {
  const p = state.pairing;
  if (!p) return;
  // Reached over Tailscale or the relay, the Mac's LAN address is not one to come back to.
  const away = (!!p.ts && state.via === p.ts) || (!!p.relay && state.via === hostOf(p.relay));
  // Paired through the relay, `host` was only a stand-in: take the Mac's LAN address.
  const standIn = !!p.relay && p.host === hostOf(p.relay);
  const ip = address && !address.startsWith('127.') && (!away || standIn) ? address : p.host;
  const next = { ...p, host: ip, local: local || p.local, ts: ts || p.ts, relay: relay || p.relay };
  if (next.host === p.host && next.local === p.local && next.ts === p.ts && next.relay === p.relay) return;
  set({ pairing: next });
  AsyncStorage.setItem(STORAGE_KEY, JSON.stringify(next));
}

/** Back in the foreground: try right away instead of waiting out the delay. */
export function resume() {
  sendAppState(true);
  if (state.pairing && (state.status === 'offline' || state.status === 'idle')) reconnect();
}

export function sendAppState(active: boolean) {
  if (ws?.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'appState', active }));
  }
}

export function registerPushToken(token: string | null, privacyMode: boolean) {
  if (!token || ws?.readyState !== WebSocket.OPEN) return;
  ws.send(JSON.stringify({ type: 'registerPush', expoPushToken: token, privacyMode }));
}

export function reconnect() {
  failures = 0;
  if (state.pairing) connect(state.pairing);
}

function send(msg: object) {
  if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
  else notice('Not connected to your Mac.', true);
}

export function sendChat(text: string, attachments: Attachment[] = []) {
  const names = attachments.map((a) => a.name);
  if (!state.sessionId) pendingNewChat = true;
  set({
    chat: [...state.chat, { kind: 'user', id: nextId(), text, attachments: names.length ? names : undefined }],
    statusText: ws?.readyState === WebSocket.OPEN ? 'Waiting for response…' : 'Queued offline…',
  });
  if (ws?.readyState !== WebSocket.OPEN) {
    void enqueueOfflineMessage(text, attachments, state.sessionId ?? undefined);
    notice('Queued offline — will send automatically when reconnected.', false);
    return;
  }
  send({ type: 'chat', text, attachments: attachments.map(({ name, mimeType, data }) => ({ name, mimeType, data })) });
}
export const setModel = (model: string) => send({ type: 'setModel', model });
export const setMode = (mode: string) => send({ type: 'setMode', mode });

/** Answers Claude's request to use a tool. Approving a plan also starts editing. */
export function answerPermission(id: string, allow: boolean) {
  const item = state.chat.find((c) => c.kind === 'permission' && c.id === id);
  if (!item || item.kind !== 'permission' || item.answer) return;
  send({ type: 'permission', requestId: id, allow, input: item.input });
  setAnswer(id, allow ? 'allowed' : 'denied');
  if (allow && item.tool === 'ExitPlanMode' && state.permissionModes.includes('acceptEdits')) setMode('acceptEdits');
}

function setAnswer(id: string, answer: 'allowed' | 'denied' | 'cancelled') {
  set({ chat: state.chat.map((c) => (c.kind === 'permission' && c.id === id && !c.answer ? { ...c, answer } : c)) });
}
export const interrupt = () => send({ type: 'interrupt' });
export const listSessions = () => send({ type: 'listSessions' });
export const listProjects = () => send({ type: 'listProjects' });
export function openSession(id: string) {
  pendingNewChat = false;
  liveTurnRunning = false;
  historyCount = 0;
  set({ chat: [], sessionId: id, busy: false, waiting: false, statusText: null, liveSession: false, historyMore: false, loadingMore: false });
  send({ type: 'openSession', id });
}
export function newChat() {
  pendingNewChat = false;
  liveTurnRunning = false;
  historyCount = 0;
  set({ chat: [], sessionId: null, busy: false, waiting: false, statusText: null, liveSession: false, historyMore: false, loadingMore: false });
  send({ type: 'newChat' });
}

/** *Show more*: the page of messages before the ones shown. */
export function loadEarlier() {
  if (!state.sessionId || !state.historyMore || state.loadingMore) return;
  set({ loadingMore: true });
  send({ type: 'moreHistory', id: state.sessionId, have: historyCount });
}

/** Pins or unpins a chat in the Mac's sidebar; shown at once, confirmed by its next list. */
export function pinSession(id: string, pinned: boolean) {
  set({ sessions: state.sessions.map((s) => (s.id === id ? { ...s, pinned } : s)) });
  send({ type: 'pinSession', id, pinned });
}

let runStartedAt: Record<string, number> = {};

export function runCommand(command: string) {
  const id = nextId();
  runStartedAt[id] = Date.now();
  set({ runs: [...state.runs, { id, command, output: '', running: true }] });
  send({ type: 'exec', id, command });
}
export const killCommand = (id: string) => send({ type: 'kill', id });
export const clearRuns = () => set({ runs: state.runs.filter((r) => r.running) });

export const listDir = (path?: string) => send({ type: 'listDir', path });

function setPr(patch: Partial<PrState>) {
  set({ pr: { ...state.pr, ...patch } });
}
export function listPrs() {
  setPr({ loadingList: true, listError: null });
  send({ type: 'listPrs' });
}
export function openPr(number: number) {
  setPr({ loadingDetail: number, detailError: null, reviewResult: null });
  send({ type: 'prDetail', number });
}
export const closePr = () => setPr({ detail: null, detailError: null, loadingDetail: null, reviewResult: null });
export function reviewPr(number: number, action: PrReviewAction, body: string) {
  setPr({ reviewing: true, reviewResult: null });
  send({ type: 'prReview', number, action, body });
}
export const setCwd = (cwd: string) => send({ type: 'setCwd', cwd });

function notice(text: string, isError = false) {
  set({ chat: [...state.chat, { kind: 'notice', id: nextId(), text, isError }] });
}

function updateRun(id: string, f: (r: ExecRun) => ExecRun) {
  set({ runs: state.runs.map((r) => (r.id === id ? f(r) : r)) });
}

// Claude Code stream-json → chat items.
// `replay` rebuilds the transcript (adds user rows); `notify` still fires
// done/approval alerts — true for `tail`, where the turn runs live on the Mac.
function onClaudeEvent(ev: any, replay = false, notify = !replay) {
  if (ev.session_id && ev.session_id !== state.sessionId) set({ sessionId: ev.session_id });
  if (replay && ev.type === 'user') {
    const text = (ev.message?.content ?? []).filter((b: any) => b.type === 'text').map((b: any) => b.text).join('\n').trim();
    if (text) set({ chat: [...state.chat, { kind: 'user', id: nextId(), text }] });
  }
  if (ev.type === 'assistant') {
    const items: ChatItem[] = [];
    for (const block of ev.message?.content ?? []) {
      if (block.type === 'text' && block.text?.trim()) items.push({ kind: 'assistant', id: nextId(), text: block.text });
      if (block.type === 'tool_use') items.push({ kind: 'tool', id: block.id, name: block.name, summary: toolSummary(block.input) });
    }
    if (items.length) set({ chat: [...state.chat, ...items] });
  } else if (ev.type === 'user') {
    // Tool results come back as user messages.
    for (const block of ev.message?.content ?? []) {
      if (block.type !== 'tool_result') continue;
      const text = typeof block.content === 'string' ? block.content : (block.content ?? []).map((c: any) => c.text ?? '').join('\n');
      set({ chat: state.chat.map((c) => (c.kind === 'tool' && c.id === block.tool_use_id ? { ...c, result: text, isError: block.is_error } : c)) });
    }
  } else if (ev.type === 'control_request' && ev.request?.subtype === 'can_use_tool') {
    const r = ev.request;
    set({ chat: [...state.chat, { kind: 'permission', id: ev.request_id, tool: r.tool_name, input: r.input ?? {} }] });
    if (notify) {
      notifyApprovalNeeded({
        tool: r.tool_name ?? 'tool',
        summary: toolSummary(r.input),
        sessionId: state.sessionId,
      });
    }
  } else if (ev.type === 'control_cancel_request') {
    setAnswer(ev.request_id, 'cancelled');
  } else if (ev.type === 'result') {
    if (ev.is_error) notice(ev.result || 'Claude stopped with an error.', true);
    if (notify) {
      const lastAssistant = [...state.chat].reverse().find((c) => c.kind === 'assistant');
      const title =
        state.sessions.find((s) => s.id === state.sessionId)?.title
        || state.cwd.split('/').filter(Boolean).pop()
        || 'Korupsi';
      const preview =
        (typeof ev.result === 'string' && ev.result.trim())
        || (lastAssistant?.kind === 'assistant' ? lastAssistant.text.trim() : '');
      notifyTurnDone({
        title,
        preview,
        isError: !!ev.is_error,
        sessionId: state.sessionId,
      });
    }
    listSessions(); // a new chat now has a saved transcript
  }
}

function toolSummary(input: any): string {
  if (!input) return '';
  return String(input.command ?? input.file_path ?? input.pattern ?? input.url ?? input.description ?? JSON.stringify(input)).slice(0, 160);
}

function onMessage(msg: any) {
  switch (msg.type) {
    case 'welcome': {
      failures = 0;
      remember(msg.address, msg.localHost, msg.tailscale, msg.relay);
      set({ scope: msg.scope ?? 'full' });
      // A new socket starts in the Mac's folder: put back the one picked here
      // and the chat that was open, so the next prompt continues it.
      const want = state.cwd;
      const reopen = state.sessionId;
      restoring = want && want !== msg.cwd ? want : null;
      const modes: string[] = msg.permissionModes ?? [];
      const model = picked.model && picked.model !== (msg.model ?? 'default') ? picked.model : null;
      const mode = picked.permissionMode && picked.permissionMode !== msg.permissionMode && modes.includes(picked.permissionMode)
        ? picked.permissionMode : null;
      if (msg.theme) applyHostTheme(msg.theme);
      if (msg.widgets) saveWidgets(msg.widgets);
      set({
        status: 'connected', hostname: msg.hostname, cwd: restoring ?? msg.cwd,
        model: model ?? msg.model ?? 'default', permissionMode: mode ?? msg.permissionMode, permissionModes: modes,
      });
      if (model) send({ type: 'setModel', model });
      if (mode) send({ type: 'setMode', mode });
      if (restoring) send({ type: 'setCwd', cwd: restoring });
      if (reopen) send({ type: 'openSession', id: reopen });
      const push = getCachedPushToken();
      if (push.token) registerPushToken(push.token, push.privacyMode);
      sendAppState(AppState.currentState === 'active');
      listSessions();
      void flushOfflineQueue(async (m) => {
        if (ws?.readyState !== WebSocket.OPEN) return false;
        ws.send(JSON.stringify({ type: 'chat', text: m.text, attachments: (m.attachments ?? []).map(({ name, mimeType, data }) => ({ name, mimeType, data })) }));
        return true;
      });
      break;
    }
    case 'theme':
      applyHostTheme(msg);
      break;
    case 'widgets':
      saveWidgets(msg.widgets);
      break;
    case 'paired': {
      // Connected with the QR's shared key: the Mac made this phone its own.
      const p = state.pairing;
      if (!p || !msg.token) break;
      const next = { ...p, token: msg.token, port: msg.port ?? p.port };
      set({ pairing: next });
      AsyncStorage.setItem(STORAGE_KEY, JSON.stringify(next));
      break;
    }
    case 'scope':
      set({ scope: msg.scope ?? 'full' });
      break;
    case 'settings':
      picked = { model: msg.model, permissionMode: msg.permissionMode };
      AsyncStorage.setItem(SETTINGS_KEY, JSON.stringify(picked));
      set({ model: msg.model, permissionMode: msg.permissionMode });
      break;
    case 'busy':
      // A turn that ended can't be waiting on an answer any more.
      set({
        busy: !!msg.busy,
        ...(msg.busy
          ? { statusText: state.statusText ?? 'Waiting for response…' }
          : { waiting: false, statusText: null }),
      });
      if (!msg.busy) for (const c of state.chat) if (c.kind === 'permission' && !c.answer) setAnswer(c.id, 'cancelled');
      break;
    case 'chatSnapshot': {
      const id = String(msg.id ?? '');
      const promotedFrom = typeof msg.promotedFrom === 'string' ? msg.promotedFrom : null;
      const matchesCurrent =
        (!!state.sessionId && (state.sessionId === id || (!!promotedFrom && state.sessionId === promotedFrom)))
        || (pendingNewChat && !state.sessionId && !!id);
      if (!matchesCurrent) break;
      const sameSession = state.sessionId === id || (!!promotedFrom && state.sessionId === promotedFrom);
      const wasBusy = sameSession && (state.busy || liveTurnRunning);
      const wasWaiting = sameSession && state.waiting;
      pendingNewChat = false;
      const nextBusy = !!msg.busy;
      const nextWaiting = !!msg.waiting;
      const nextItems: ChatItem[] = Array.isArray(msg.items) ? msg.items : [];
      liveTurnRunning = nextBusy;
      set({
        sessionId: id,
        chat: nextItems,
        busy: nextBusy,
        waiting: nextWaiting,
        statusText: typeof msg.statusText === 'string' ? msg.statusText : (nextBusy ? 'Waiting for response…' : null),
        liveSession: !!msg.live,
        historyMore: false,
      });
      if (sameSession && !wasWaiting && nextWaiting) {
        const pendingPerm = [...nextItems].reverse().find((c) => c.kind === 'permission' && !c.answer);
        if (pendingPerm && pendingPerm.kind === 'permission') {
          notifyApprovalNeeded({
            tool: pendingPerm.tool ?? 'tool',
            summary: toolSummary(pendingPerm.input),
            sessionId: id,
          });
        }
      } else if (sameSession && wasBusy && !nextBusy) {
        const lastAssistant = [...nextItems].reverse().find((c) => c.kind === 'assistant');
        const title =
          (typeof msg.title === 'string' && msg.title.trim())
          || state.sessions.find((s) => s.id === id)?.title
          || state.cwd.split('/').filter(Boolean).pop()
          || 'Korupsi';
        const preview = lastAssistant?.kind === 'assistant' ? lastAssistant.text.trim() : '';
        notifyTurnDone({ title, preview, isError: false, sessionId: id });
      }
      break;
    }
    case 'claude':
      onClaudeEvent(msg.event);
      break;
    case 'sessions': {
      const sessions: SessionSummary[] = msg.sessions ?? [];
      const active = state.sessionId ? sessions.find((s) => s.id === state.sessionId) : undefined;
      if (active && state.liveSession) {
        // The Mac sends this before the matching `chatSnapshot`; keep the
        // running flag so that snapshot still sees busy → idle and notifies.
        if (active.running) liveTurnRunning = true;
        set({
          sessions,
          busy: active.running ?? state.busy,
          waiting: active.waiting ?? state.waiting,
          statusText: active.status ?? (active.running ? state.statusText ?? 'Waiting for response…' : null),
        });
      } else {
        set({ sessions });
      }
      break;
    }
    case 'history':
      quiet = true;
      try {
        historyCount = (msg.events ?? []).length;
        set({ chat: [], sessionId: msg.id, liveSession: false, waiting: false, statusText: null, historyMore: !!msg.more, loadingMore: false });
        for (const ev of msg.events ?? []) onClaudeEvent(ev, true);
      } finally {
        quiet = false;
        set({});
      }
      break;
    case 'historyMore': {
      if (msg.id !== state.sessionId) break;
      // Replays the older page on its own, then puts it above what's shown.
      const shown = state.chat;
      quiet = true;
      try {
        set({ chat: [] });
        for (const ev of msg.events ?? []) onClaudeEvent(ev, true, false);
        historyCount += (msg.events ?? []).length;
        set({ chat: [...state.chat, ...shown], historyMore: !!msg.more, loadingMore: false });
      } finally {
        quiet = false;
        set({});
      }
      break;
    }
    case 'tail':
      // New messages in the open chat, written by a turn running on the Mac.
      if (msg.id === state.sessionId) for (const ev of msg.events ?? []) onClaudeEvent(ev, true, true);
      break;
    case 'projects':
      set({ projects: msg.projects ?? [] });
      break;
    case 'cwd':
      AsyncStorage.setItem(CWD_KEY, msg.cwd);
      if (msg.cwd === restoring) {
        restoring = null;
        set({ cwd: msg.cwd });
        break;
      }
      restoring = null;
      pendingNewChat = false;
      liveTurnRunning = false;
      set({ cwd: msg.cwd, chat: [], sessionId: null, busy: false, waiting: false, statusText: null, liveSession: false });
      setPr({ list: null, listError: null, detail: null, detailError: null, loadingDetail: null, reviewResult: null });
      listSessions();
      notice(`Working in ${msg.cwd}`);
      break;
    case 'dir':
      set({ dir: { path: msg.path, parent: msg.parent, entries: msg.entries } });
      break;
    case 'prs':
      setPr({ list: msg.prs ?? [], listError: msg.error ?? null, loadingList: false });
      break;
    case 'prDetail':
      // An answer for a PR the phone already left is dropped.
      if (state.pr.loadingDetail === null) break;
      setPr({ detail: msg.pr ?? null, detailError: msg.error ?? null, loadingDetail: null });
      break;
    case 'prReviewed': {
      const done: Record<string, string> = { approve: 'Approved', request_changes: 'Changes requested', comment: 'Comment posted' };
      setPr({ reviewing: false, reviewResult: { number: msg.number, ok: !!msg.ok, message: msg.ok ? (done[msg.action] ?? 'Review sent') : (msg.error ?? 'Review failed') } });
      if (msg.ok) {
        listPrs();
        // Refresh the open PR, keeping the result shown.
        if (state.pr.detail?.number === msg.number) {
          setPr({ loadingDetail: msg.number });
          send({ type: 'prDetail', number: msg.number });
        }
      }
      break;
    }
    case 'runs': {
      // Commands still running on the Mac, e.g. after the app was in the background.
      const live: ExecRun[] = (msg.runs ?? []).map((r: any) => ({ id: r.id, command: r.command, output: r.output ?? '', running: true }));
      const ids = new Set(live.map((r) => r.id));
      // A run this phone thought was running but the Mac no longer has ended while away.
      const kept = state.runs
        .filter((r) => !ids.has(r.id))
        .map((r) => (r.running ? { ...r, running: false, exitCode: r.exitCode ?? null } : r));
      set({ runs: [...kept, ...live] });
      break;
    }
    case 'execOutput':
      updateRun(msg.id, (r) => ({ ...r, output: (r.output + msg.data).slice(-50_000) }));
      break;
    case 'execExit': {
      const finished = state.runs.find((r) => r.id === msg.id);
      const elapsed = runStartedAt[msg.id] ? Date.now() - runStartedAt[msg.id] : 0;
      delete runStartedAt[msg.id];
      updateRun(msg.id, (r) => ({ ...r, running: false, exitCode: msg.code }));
      if (finished && (elapsed >= 5000 || AppState.currentState !== 'active')) {
        notifyCommandDone(finished.command, msg.code ?? null);
      }
      break;
    }
    case 'error': {
      // An older Korupsi on the Mac doesn't know the newer requests: say so
      // where they were asked, instead of spinning forever.
      const unknown = String(msg.message ?? '').match(/^Unknown message (\w+)/)?.[1];
      const update = 'Update Korupsi on your Mac to use this.';
      if (unknown === 'listPrs') return setPr({ loadingList: false, list: [], listError: `Pull requests need a newer Korupsi on your Mac. ${update}` });
      if (unknown === 'prDetail') return setPr({ loadingDetail: null, detailError: update });
      if (unknown === 'prReview') return setPr({ reviewing: false, reviewResult: { number: state.pr.detail?.number ?? 0, ok: false, message: update } });
      if (unknown === 'moreHistory') {
        set({ loadingMore: false, historyMore: false });
        return notice(`Earlier messages need a newer Korupsi on your Mac. ${update}`);
      }
      if (unknown === 'pinSession') {
        listSessions(); // undo the pin shown ahead of time
        return notice(`Pinning needs a newer Korupsi on your Mac. ${update}`);
      }
      if (state.loadingMore) set({ loadingMore: false });
      notice(msg.message, true);
      break;
    }
  }
}
