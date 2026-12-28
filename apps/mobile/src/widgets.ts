// The agents' Home Screen widgets and "Ask Korupsi" from Siri.
// The Mac sends the widgets (`phone_widget` tool); they're saved in the App
// Group the widget extension (targets/widget) reads, and a tapped widget
// button or a Siri request comes back here as a message to send.
import { ExtensionStorage } from '@bacons/apple-targets';
import { Platform } from 'react-native';

export const APP_GROUP = 'group.dev.reistudio.korupsi.mobile';

export type AgentWidget = {
  id: string;
  title: string;
  kind: 'text' | 'gauge' | 'checklist';
  text?: string;
  value?: number;
  items?: { text: string; done?: boolean }[];
  buttons?: { label: string; send: string }[];
  /** The Mac folder whose chat the buttons talk to. */
  folder?: string;
  updatedAt?: number;
};

const storage = Platform.OS === 'ios' ? new ExtensionStorage(APP_GROUP) : null;
let widgets: AgentWidget[] = [];
let saved = '';

/** Keeps the Mac's list and redraws the widget when it changed. */
export function saveWidgets(list: unknown) {
  widgets = Array.isArray(list) ? (list as AgentWidget[]) : [];
  const json = JSON.stringify(widgets);
  if (json === saved) return;
  saved = json;
  try {
    storage?.set('widgets', json);
    ExtensionStorage.reloadWidget('AgentWidget');
  } catch {
    // An older build without the widget extension.
  }
}

/** What a widget link asks for: `korupsi://widget?id=…&b=<button>`. */
export function widgetAction(url: string): { send?: string; folder?: string } | null {
  const m = url.match(/^korupsi:\/\/widget\?(.*)$/);
  if (!m) return null;
  const q = new URLSearchParams(m[1]);
  const w = widgets.find((x) => x.id === q.get('id'));
  if (!w) return {};
  const b = q.get('b');
  const button = b === null ? undefined : w.buttons?.[Number(b)];
  return { send: button?.send, folder: w.folder };
}

/** A message given to Siri ("Ask Korupsi"), once; the intent saved it for us. */
export function takePendingAsk(): string | null {
  if (!storage) return null;
  try {
    const text = storage.get('pendingAsk');
    if (text) storage.remove('pendingAsk');
    return text?.trim() || null;
  } catch {
    return null;
  }
}
