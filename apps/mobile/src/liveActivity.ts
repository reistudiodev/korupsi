// The Live Activity for the turn the phone is watching: started
// when Claude starts working, updated with its status, ended with its answer.
// Without a push relay (G1) it only changes while the app is running.
import { endTurnActivity, liveActivitiesSupported, startTurnActivity, updateTurnActivity } from '../modules/korupsi-live';
import { getBridgeState, subscribeBridge } from './bridge';

/** ActivityKit limits updates; status text changes often while streaming. */
const MIN_UPDATE_MS = 1500;

export function startLiveActivities(): () => void {
  if (!liveActivitiesSupported()) return () => {};
  let running = false;
  let lastSent = '';
  let lastAt = 0;
  let pendingTimer: ReturnType<typeof setTimeout> | null = null;

  const tick = () => {
    const s = getBridgeState();
    const busy = s.busy && s.status === 'connected';
    const status = s.waiting ? 'Waiting for your approval' : s.statusText || 'Working…';
    if (busy && !running) {
      running = true;
      lastSent = status + s.waiting;
      lastAt = Date.now();
      const title = s.sessions.find((x) => x.id === s.sessionId)?.title || 'Claude';
      const folder = s.cwd.split('/').filter(Boolean).pop() ?? s.cwd;
      void startTurnActivity(title, folder, status, s.waiting);
    } else if (busy && running && status + s.waiting !== lastSent) {
      const wait = MIN_UPDATE_MS - (Date.now() - lastAt);
      if (wait > 0) {
        pendingTimer ??= setTimeout(() => { pendingTimer = null; tick(); }, wait);
        return;
      }
      lastSent = status + s.waiting;
      lastAt = Date.now();
      void updateTurnActivity(status, s.waiting);
    } else if (!busy && running) {
      running = false;
      if (pendingTimer) clearTimeout(pendingTimer);
      pendingTimer = null;
      const last = [...s.chat].reverse().find((c) => c.kind === 'assistant' || (c.kind === 'notice' && c.isError));
      const failed = last?.kind === 'notice';
      const text = last && 'text' in last ? last.text.replace(/\s+/g, ' ').trim().slice(0, 120) : '';
      void endTurnActivity(text || (s.status === 'connected' ? 'Done' : 'Disconnected from your Mac'), failed);
    }
  };
  return subscribeBridge(tick);
}
