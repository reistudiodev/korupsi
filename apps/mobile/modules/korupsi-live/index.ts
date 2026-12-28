// The turn Live Activity: iOS only; elsewhere every call does nothing.
import { requireOptionalNativeModule } from 'expo-modules-core';

type Native = {
  isSupported(): boolean;
  start(title: string, folder: string, status: string, waiting: boolean): Promise<string>;
  update(status: string, waiting: boolean): Promise<void>;
  end(status: string, failed: boolean): Promise<void>;
};

const native = requireOptionalNativeModule<Native>('KorupsiLive');

/**
 * Whether this app binary has the native parts this module ships with. An OTA update can reach an older binary: iOS features that need
 * new native config (e.g. the microphone for videos) check this first.
 */
export const hasWave20Native = native != null;

export const liveActivitiesSupported = (): boolean => {
  try {
    return !!native?.isSupported();
  } catch {
    return false;
  }
};
export const startTurnActivity = (title: string, folder: string, status: string, waiting: boolean) =>
  native?.start(title, folder, status, waiting).catch(() => null) ?? Promise.resolve(null);
export const updateTurnActivity = (status: string, waiting: boolean) => native?.update(status, waiting).catch(() => {}) ?? Promise.resolve();
export const endTurnActivity = (status: string, failed: boolean) => native?.end(status, failed).catch(() => {}) ?? Promise.resolve();
