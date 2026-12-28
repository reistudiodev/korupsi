// Offline message + attachment queue.
import AsyncStorage from '@react-native-async-storage/async-storage';
import type { Attachment } from './bridge';

const QUEUE_KEY = 'korupsi.mobile.offlineQueue.v1';

export type QueuedMessage = {
  id: string;
  sessionId?: string;
  text: string;
  attachments?: Attachment[];
  queuedAt: number;
};

export async function loadOfflineQueue(): Promise<QueuedMessage[]> {
  try {
    const raw = await AsyncStorage.getItem(QUEUE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

export async function enqueueOfflineMessage(
  text: string,
  attachments?: Attachment[],
  sessionId?: string,
): Promise<QueuedMessage> {
  const queue = await loadOfflineQueue();
  const entry: QueuedMessage = {
    id: `offline-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    sessionId,
    text,
    attachments,
    queuedAt: Date.now(),
  };
  queue.push(entry);
  await AsyncStorage.setItem(QUEUE_KEY, JSON.stringify(queue));
  return entry;
}

export async function removeOfflineMessage(id: string): Promise<void> {
  const queue = (await loadOfflineQueue()).filter((m) => m.id !== id);
  await AsyncStorage.setItem(QUEUE_KEY, JSON.stringify(queue));
}

export async function flushOfflineQueue(
  send: (msg: QueuedMessage) => Promise<boolean>,
): Promise<number> {
  const queue = await loadOfflineQueue();
  let sent = 0;
  const remaining: QueuedMessage[] = [];
  for (const msg of queue) {
    const ok = await send(msg).catch(() => false);
    if (ok) {
      sent += 1;
    } else {
      remaining.push(msg);
    }
  }
  await AsyncStorage.setItem(QUEUE_KEY, JSON.stringify(remaining));
  return sent;
}
