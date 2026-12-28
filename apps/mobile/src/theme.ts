// Dynamic theme store synced from the Korupsi Mac / Desktop app
// (apps/macos/Sources/KorupsiMac/Theme.swift & apps/desktop/src/theme.rs).
// Persists the last synced theme in AsyncStorage so cold-start matches immediately.
import AsyncStorage from '@react-native-async-storage/async-storage';
import { useSyncExternalStore } from 'react';
import { Appearance, StyleSheet, TextStyle, ViewStyle } from 'react-native';

export type ThemeColors = {
  background: string;
  sidebar: string;
  rail: string;
  card: string;
  raised: string;
  muted: string;
  border: string;
  borderStrong: string;
  foreground: string;
  mutedForeground: string;
  textMuted: string;
  accent: string;
  accentFill: string;
  onAccent: string;
  green: string;
  destructive: string;
  warning: string;
  user: string;
  scrim: string;
  /** Tinted backgrounds behind icons, chips and banners (friendly redesign). */
  accentSoft: string;
  successSoft: string;
  warningSoft: string;
  dangerSoft: string;
  info: string;
};

export type ThemeShape = {
  radiusScale: number;
  borderWidth: number;
  buttonBorder: number;
  shadowX: number;
  shadowY: number;
  shadowColor: string;
  buttonWeight: TextStyle['fontWeight'];
};

export type ThemePreference = 'follow' | 'dark' | 'light';

export type HostThemePayload = {
  id?: string;
  label?: string;
  isDark?: boolean;
  colors?: Partial<ThemeColors>;
  shape?: Partial<Omit<ThemeShape, 'buttonWeight'>> & { buttonWeight?: number | string };
};

export type ThemeSnapshot = {
  id: string;
  label: string;
  isDark: boolean;
  colors: ThemeColors;
  shape: ThemeShape;
  preference: ThemePreference;
  hostTheme: HostThemePayload | null;
};

// Friendly palette (ui-ux-pro-max "AI/Chatbot Platform"): brand purple on a
// warm lavender/indigo base instead of grey-black; every text colour keeps
// 4.5:1 or more on background, card and raised.
export const DARK_COLORS: ThemeColors = {
  background: '#15122A',
  sidebar: '#1A1631',
  rail: '#110E22',
  card: '#211C3B',
  raised: '#2A2449',
  muted: '#2A2449',
  border: '#2F2950',
  borderStrong: '#463E70',
  foreground: '#F1EEFF',
  mutedForeground: '#B9B2DC',
  textMuted: '#9790BE',
  accent: '#B69CFF',
  accentFill: '#7C3AED',
  onAccent: '#FFFFFF',
  green: '#34D399',
  destructive: '#FB7185',
  warning: '#FBBF24',
  user: '#2E2755',
  scrim: 'rgba(8,6,20,0.62)',
  accentSoft: '#2B2350',
  successSoft: '#12302A',
  warningSoft: '#352A12',
  dangerSoft: '#3A1A27',
  info: '#22D3EE',
};

export const LIGHT_COLORS: ThemeColors = {
  background: '#FAF7FF',
  sidebar: '#F4EFFF',
  rail: '#EEE8FB',
  card: '#FFFFFF',
  raised: '#F1ECFD',
  muted: '#F1ECFD',
  border: '#E6DEFA',
  borderStrong: '#CFC2F2',
  foreground: '#1E1B4B',
  mutedForeground: '#4C4775',
  textMuted: '#655F8E',
  accent: '#6D28D9',
  accentFill: '#7C3AED',
  onAccent: '#FFFFFF',
  green: '#047857',
  destructive: '#DC2626',
  warning: '#B45309',
  user: '#EDE5FF',
  scrim: 'rgba(30,27,75,0.35)',
  accentSoft: '#EFE7FF',
  successSoft: '#E3F7EE',
  warningSoft: '#FFF4E0',
  dangerSoft: '#FDE8EA',
  info: '#0E7490',
};

export const DEFAULT_SHAPE: ThemeShape = {
  radiusScale: 1,
  borderWidth: 1,
  buttonBorder: 0,
  shadowX: 0,
  shadowY: 0,
  shadowColor: '#000000',
  buttonWeight: '700',
};

export const space = { xs: 4, sm: 8, md: 12, lg: 16, xl: 24, xxl: 32 };
export const radius = { sm: 12, md: 16, lg: 22, xl: 28, pill: 999 };
export const mono = 'Menlo';

/** Nunito (rounded, friendly), loaded in App.tsx; one family per weight. */
export const FONTS = {
  '400': 'Nunito_400Regular',
  '600': 'Nunito_600SemiBold',
  '700': 'Nunito_700Bold',
  '800': 'Nunito_800ExtraBold',
} as const;

/** The Nunito face nearest `weight` (custom fonts ignore `fontWeight`). */
export function font(weight: TextStyle['fontWeight'] = '400'): TextStyle {
  const n = weight === 'bold' ? 700 : weight === 'normal' || weight === undefined ? 400 : Number(weight) || 400;
  return { fontFamily: n >= 800 ? FONTS['800'] : n >= 700 ? FONTS['700'] : n >= 550 ? FONTS['600'] : FONTS['400'] };
}

/** Press feedback and screen motion, shared so every control feels the same. */
export const motion = { press: 120, release: 180, pressScale: 0.97 };

/** A soft, blurred lift for cards (instead of hairlines); themes with hard shadows keep theirs. */
export function softShadow(shape: ThemeShape, isDark: boolean, level: 1 | 2 = 1): ViewStyle {
  if (shape.shadowX > 0 || shape.shadowY > 0) return hardShadow(shape);
  const y = level === 1 ? 2 : 8;
  const blur = level === 1 ? 10 : 24;
  const alpha = isDark ? (level === 1 ? 0.35 : 0.5) : level === 1 ? 0.07 : 0.12;
  return { boxShadow: `0px ${y}px ${blur}px 0px rgba(30,27,75,${alpha})` } as ViewStyle;
}

/** `#rrggbb` at `alpha` (0–1); other colour strings come back unchanged. */
export function withAlpha(color: string, alpha: number): string {
  if (!/^#[0-9a-f]{6}$/i.test(color)) return color;
  return color + Math.round(Math.min(1, Math.max(0, alpha)) * 255).toString(16).padStart(2, '0');
}

const HOST_THEME_KEY = 'korupsi.hostTheme';
const THEME_PREF_KEY = 'korupsi.themePref';

function clamp(n: number, min: number, max: number, fallback: number): number {
  return typeof n === 'number' && Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback;
}

function normalizeWeight(w: number | string | undefined): TextStyle['fontWeight'] {
  if (typeof w === 'number' && Number.isFinite(w)) {
    const bucket = Math.min(900, Math.max(100, Math.round(w / 100) * 100));
    return String(bucket) as TextStyle['fontWeight'];
  }
  if (typeof w === 'string' && /^(100|200|300|400|500|600|700|800|900|normal|bold)$/.test(w)) {
    return w as TextStyle['fontWeight'];
  }
  return '600';
}

function buildSnapshot(hostTheme: HostThemePayload | null, preference: ThemePreference): ThemeSnapshot {
  if (preference === 'dark') {
    return { id: 'default-dark', label: 'Default Dark', isDark: true, colors: DARK_COLORS, shape: DEFAULT_SHAPE, preference, hostTheme };
  }
  if (preference === 'light') {
    return { id: 'default-light', label: 'Default Light', isDark: false, colors: LIGHT_COLORS, shape: DEFAULT_SHAPE, preference, hostTheme };
  }
  if (!hostTheme) {
    // Not synced with a Mac yet: follow the phone's light/dark setting.
    const dark = Appearance.getColorScheme() !== 'light';
    return dark
      ? { id: 'default-dark', label: 'Default Dark', isDark: true, colors: DARK_COLORS, shape: DEFAULT_SHAPE, preference, hostTheme: null }
      : { id: 'default-light', label: 'Default Light', isDark: false, colors: LIGHT_COLORS, shape: DEFAULT_SHAPE, preference, hostTheme: null };
  }
  const isDark = hostTheme.isDark ?? true;
  const base = isDark ? DARK_COLORS : LIGHT_COLORS;
  const incoming = hostTheme.colors ?? {};
  const colors: ThemeColors = { ...base };
  for (const key of Object.keys(base) as (keyof ThemeColors)[]) {
    const val = incoming[key];
    if (typeof val === 'string' && val.trim().length > 0) colors[key] = val;
  }
  // The Mac's themes don't have the soft tints: make them from its colours.
  const tint = isDark ? 0.18 : 0.12;
  if (!incoming.accentSoft) colors.accentSoft = withAlpha(colors.accent, tint);
  if (!incoming.successSoft) colors.successSoft = withAlpha(colors.green, tint);
  if (!incoming.warningSoft) colors.warningSoft = withAlpha(colors.warning, tint);
  if (!incoming.dangerSoft) colors.dangerSoft = withAlpha(colors.destructive, tint);
  const sh = hostTheme.shape ?? {};
  const shape: ThemeShape = {
    radiusScale: clamp(sh.radiusScale ?? 1, 0, 2, 1),
    borderWidth: clamp(sh.borderWidth ?? 1, 0.5, 4, 1),
    buttonBorder: clamp(sh.buttonBorder ?? 0, 0, 4, 0),
    shadowX: clamp(sh.shadowX ?? 0, 0, 8, 0),
    shadowY: clamp(sh.shadowY ?? 0, 0, 8, 0),
    shadowColor: typeof sh.shadowColor === 'string' && sh.shadowColor ? sh.shadowColor : '#000000',
    buttonWeight: normalizeWeight(sh.buttonWeight),
  };
  return {
    id: hostTheme.id || (isDark ? 'default-dark' : 'default-light'),
    label: hostTheme.label || (isDark ? 'Default Dark' : 'Default Light'),
    isDark,
    colors,
    shape,
    preference,
    hostTheme,
  };
}

let current: ThemeSnapshot = buildSnapshot(null, 'follow');
const listeners = new Set<() => void>();

// Before a Mac theme arrives the default follows the phone; keep it in step.
Appearance.addChangeListener(() => {
  if (!current.hostTheme && current.preference === 'follow') emit(buildSnapshot(null, 'follow'));
});

function emit(next: ThemeSnapshot) {
  current = next;
  listeners.forEach((l) => l());
}

export async function restoreTheme() {
  try {
    const [rawTheme, rawPref] = await AsyncStorage.multiGet([HOST_THEME_KEY, THEME_PREF_KEY]);
    const hostTheme: HostThemePayload | null = rawTheme[1] ? JSON.parse(rawTheme[1]) : null;
    const pref = (rawPref[1] === 'dark' || rawPref[1] === 'light' || rawPref[1] === 'follow') ? rawPref[1] : 'follow';
    emit(buildSnapshot(hostTheme, pref));
  } catch {
    // Keep default fallback if stored JSON is malformed.
  }
}

export function applyHostTheme(payload: HostThemePayload | null | undefined) {
  if (!payload || typeof payload !== 'object') return;
  AsyncStorage.setItem(HOST_THEME_KEY, JSON.stringify(payload)).catch(() => {});
  emit(buildSnapshot(payload, current.preference));
}

export function setThemePreference(preference: ThemePreference) {
  AsyncStorage.setItem(THEME_PREF_KEY, preference).catch(() => {});
  emit(buildSnapshot(current.hostTheme, preference));
}

export function useTheme(): ThemeSnapshot {
  return useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => current,
  );
}

/** Scales a base corner radius by the active theme's `radiusScale` (e.g., 0 for Neubrutalism). */
export function scaledRadius(base: number, shape: ThemeShape): number {
  return Math.round(base * shape.radiusScale);
}

/** Crisp zero-blur offset shadow when the theme defines `shadowX`/`shadowY` (Neubrutalism). */
export function hardShadow(shape: ThemeShape): ViewStyle {
  if (shape.shadowX <= 0 && shape.shadowY <= 0) return {};
  return {
    boxShadow: `${shape.shadowX}px ${shape.shadowY}px 0px 0px ${shape.shadowColor}`,
  } as ViewStyle;
}

/** Brutalist outline + hard shadow on buttons when the theme defines `buttonBorder`. */
export function buttonFrame(colors: ThemeColors, shape: ThemeShape): ViewStyle {
  const shadow = hardShadow(shape);
  if (shape.buttonBorder <= 0) return shadow;
  return {
    borderWidth: shape.buttonBorder,
    borderColor: colors.border,
    ...shadow,
  };
}

/** Bold divider line in thick-bordered themes, hairline otherwise. */
export function dividerWidth(shape: ThemeShape): number {
  return shape.borderWidth > 1 ? shape.borderWidth : StyleSheet.hairlineWidth;
}

/** Legacy default export for static fallbacks. Prefer `useTheme()` in components. */
export const colors = DARK_COLORS;
