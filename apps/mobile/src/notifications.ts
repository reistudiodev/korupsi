// Mobile notifications & haptics for Korupsi Mobile:
// - Tier 1: Local instant notifications + haptics when a turn finishes, needs
//   tool approval, or a long terminal command exits.
// - Tier 2: Expo Push Token registration so the paired Mac/PC can deliver
//   lock-screen push notifications when the OS suspends the LAN WebSocket.
import AsyncStorage from '@react-native-async-storage/async-storage';
import * as Haptics from 'expo-haptics';
import * as Notifications from 'expo-notifications';
import { AndroidImportance } from 'expo-notifications';
import { useSyncExternalStore } from 'react';
import { AppState, Platform } from 'react-native';

export type NotificationPrefs = {
  turnDone: boolean;
  approvals: boolean;
  pushEnabled: boolean;
  privacyMode: boolean;
};

const PREFS_KEY = 'korupsi.notificationPrefs';
const DEFAULT_PREFS: NotificationPrefs = {
  turnDone: true,
  approvals: true,
  pushEnabled: true,
  privacyMode: true,
};

// Android fixes a channel's importance when it is first created, so raising
// it to HIGH (heads-up banner) needs a new id; the old one is deleted.
const TURN_DONE_CHANNEL = 'turn-done-high';

const EAS_PROJECT_ID = '327a2828-0e52-441d-85a3-a41f77bc52be';

let prefs: NotificationPrefs = { ...DEFAULT_PREFS };
let activeTab: 'chat' | 'prs' | 'terminal' | 'folder' = 'chat';
let expoPushToken: string | null = null;
let initialized = false;
const listeners = new Set<() => void>();

function emitPrefs() {
  listeners.forEach((l) => l());
}

export function useNotificationPrefs(): NotificationPrefs {
  return useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => prefs,
  );
}

export function setActiveTab(tab: 'chat' | 'prs' | 'terminal' | 'folder') {
  activeTab = tab;
}

export async function restoreNotificationPrefs(): Promise<NotificationPrefs> {
  try {
    const raw = await AsyncStorage.getItem(PREFS_KEY);
    if (raw) prefs = { ...DEFAULT_PREFS, ...JSON.parse(raw) };
    emitPrefs();
  } catch {
    // Keep defaults.
  }
  return prefs;
}

export function updateNotificationPrefs(patch: Partial<NotificationPrefs>, onTokenChanged?: (token: string | null, privacyMode: boolean) => void) {
  prefs = { ...prefs, ...patch };
  AsyncStorage.setItem(PREFS_KEY, JSON.stringify(prefs)).catch(() => {});
  emitPrefs();
  if (onTokenChanged) {
    onTokenChanged(prefs.pushEnabled ? expoPushToken : null, prefs.privacyMode);
  }
}

export function getCachedPushToken(): { token: string | null; privacyMode: boolean } {
  return { token: prefs.pushEnabled ? expoPushToken : null, privacyMode: prefs.privacyMode };
}

/**
 * Configures foreground notification behavior, Android channels, permission
 * prompt, and fetches the Expo Push token for lock-screen delivery.
 */
export async function initNotifications(
  onTapSession?: (sessionId?: string) => void,
  onPushToken?: (token: string, privacyMode: boolean) => void,
): Promise<() => void> {
  await restoreNotificationPrefs();

  if (!initialized) {
    initialized = true;
    Notifications.setNotificationHandler({
      handleNotification: async () => ({
        shouldShowBanner: true,
        shouldShowList: true,
        shouldPlaySound: true,
        shouldSetBadge: false,
      }),
    });

    if (Platform.OS === 'android') {
      await Notifications.deleteNotificationChannelAsync('turn-done').catch(() => {});
      await Notifications.setNotificationChannelAsync(TURN_DONE_CHANNEL, {
        name: 'Completed answers',
        importance: AndroidImportance.HIGH,
        vibrationPattern: [0, 180, 120, 180],
        sound: 'default',
      }).catch(() => {});
      await Notifications.setNotificationChannelAsync('approval', {
        name: 'Tool approvals',
        importance: AndroidImportance.HIGH,
        vibrationPattern: [0, 250, 150, 250],
        sound: 'default',
      }).catch(() => {});
    }
  }

  try {
    const existing = await Notifications.getPermissionsAsync();
    let status = existing.status;
    if (status !== 'granted') {
      const req = await Notifications.requestPermissionsAsync();
      status = req.status;
    }
    if (status === 'granted' && prefs.pushEnabled) {
      const tokenRes = await Notifications.getExpoPushTokenAsync({ projectId: EAS_PROJECT_ID }).catch(() => null);
      if (tokenRes?.data) {
        expoPushToken = tokenRes.data;
        onPushToken?.(tokenRes.data, prefs.privacyMode);
      }
    }
  } catch {
    // Simulators or offline devices without push entitlements still get local notifications.
  }

  const sub = Notifications.addNotificationResponseReceivedListener((response) => {
    const data = response.notification.request.content.data as { sessionId?: string } | undefined;
    onTapSession?.(typeof data?.sessionId === 'string' && data.sessionId ? data.sessionId : undefined);
  });

  return () => sub.remove();
}

function shouldShowBanner(): boolean {
  return AppState.currentState !== 'active' || activeTab !== 'chat';
}

export function notifyTurnDone(opts: { title: string; preview: string; isError: boolean; sessionId?: string | null }) {
  if (!prefs.turnDone) return;
  Haptics.notificationAsync(
    opts.isError ? Haptics.NotificationFeedbackType.Error : Haptics.NotificationFeedbackType.Success,
  ).catch(() => {});

  // Always banner a finished turn, even with Chat open: it is the "done" signal.
  const body = opts.isError
    ? (opts.preview || 'Turn stopped with an error.')
    : prefs.privacyMode
      ? 'Your question is done. Tap to view.'
      : (opts.preview || 'Answer ready. Tap to view.');

  Notifications.scheduleNotificationAsync({
    content: {
      title: opts.isError ? `${opts.title} — Error` : `${opts.title} — Done`,
      body: body.slice(0, 140),
      sound: 'default',
      data: { kind: 'result', sessionId: opts.sessionId ?? '' },
      ...(Platform.OS === 'android' ? { channelId: TURN_DONE_CHANNEL } : {}),
    },
    trigger: null,
  }).catch(() => {});
}

export function notifyApprovalNeeded(opts: { tool: string; summary: string; sessionId?: string | null }) {
  if (!prefs.approvals) return;
  Haptics.notificationAsync(Haptics.NotificationFeedbackType.Warning).catch(() => {});

  if (!shouldShowBanner()) return;
  const body = prefs.privacyMode
    ? `Approve ${opts.tool}?`
    : (opts.summary ? `${opts.tool}: ${opts.summary}` : `Approve ${opts.tool}?`);

  Notifications.scheduleNotificationAsync({
    content: {
      title: `Approval needed: ${opts.tool}`,
      body: body.slice(0, 140),
      sound: 'default',
      data: { kind: 'permission', sessionId: opts.sessionId ?? '', tool: opts.tool },
      ...(Platform.OS === 'android' ? { channelId: 'approval' } : {}),
    },
    trigger: null,
  }).catch(() => {});
}

export function notifyCommandDone(command: string, exitCode: number | null) {
  if (!prefs.turnDone) return;
  if (AppState.currentState === 'active' && activeTab === 'terminal') {
    Haptics.notificationAsync(
      exitCode ? Haptics.NotificationFeedbackType.Error : Haptics.NotificationFeedbackType.Success,
    ).catch(() => {});
    return;
  }
  Notifications.scheduleNotificationAsync({
    content: {
      title: exitCode === 0 ? 'Command finished' : `Command exited (${exitCode ?? '–'})`,
      body: command.slice(0, 120),
      sound: 'default',
      ...(Platform.OS === 'android' ? { channelId: TURN_DONE_CHANNEL } : {}),
    },
    trigger: null,
  }).catch(() => {});
}
