import { Ionicons } from '@expo/vector-icons';
import * as Updates from 'expo-updates';
import { useEffect, useMemo, useState } from 'react';
import { ActivityIndicator, Modal, Pressable, SectionList, StyleSheet, Text, TextInput, View } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import * as Haptics from 'expo-haptics';
import { listSessions, newChat, openSession, pinSession, registerPushToken, SessionSummary, useBridge } from '../bridge';
import { updateNotificationPrefs, useNotificationPrefs } from '../notifications';
import { EmptyState } from '../components/ui';
import { buttonFrame, font, radius, scaledRadius, setThemePreference, softShadow, space, ThemeColors, ThemePreference, ThemeShape, useTheme } from '../theme';

const THEME_PREFS: { id: ThemePreference; label: string }[] = [
  { id: 'follow', label: 'App' },
  { id: 'dark', label: 'Dark' },
  { id: 'light', label: 'Light' },
];

/** The chats saved on the Mac for this folder, newest first, like the Mac's sidebar. */
export function HistoryDrawer({ visible, onClose }: { visible: boolean; onClose: () => void }) {
  const { sessions, sessionId, busy, liveSession } = useBridge();
  const switchLocked = busy && !liveSession;
  const { colors, shape, preference, label, isDark } = useTheme();
  const notif = useNotificationPrefs();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const [query, setQuery] = useState('');
  const [updateState, setUpdateState] = useState<'idle' | 'checking' | 'downloading' | 'latest' | 'error'>('idle');
  const channelLabel = Updates.channel || (__DEV__ ? 'dev' : 'embedded');
  const shortUpdateId = Updates.updateId ? Updates.updateId.slice(0, 8) : 'embedded';

  const checkUpdate = async () => {
    if (updateState === 'checking' || updateState === 'downloading') return;
    if (!Updates.isEnabled) {
      setUpdateState('latest');
      return;
    }
    setUpdateState('checking');
    try {
      const res = await Updates.checkForUpdateAsync();
      if (res.isAvailable) {
        setUpdateState('downloading');
        await Updates.fetchUpdateAsync();
        await Updates.reloadAsync();
      } else {
        setUpdateState('latest');
      }
    } catch {
      setUpdateState('error');
    }
  };
  const sections = useMemo(() => {
    const q = query.trim().toLowerCase();
    return group(q ? sessions.filter((s) => s.title.toLowerCase().includes(q)) : sessions);
  }, [sessions, query]);

  useEffect(() => {
    if (visible) listSessions();
  }, [visible]);

  const close = () => {
    setQuery('');
    onClose();
  };

  const pick = (id: string) => {
    if (id !== sessionId) openSession(id);
    close();
  };

  return (
    <Modal visible={visible} transparent animationType="fade" onRequestClose={close}>
      <View style={styles.overlay}>
        <SafeAreaView style={styles.drawer} edges={['top', 'bottom', 'left']}>
          <Pressable
            onPress={() => { newChat(); close(); }}
            disabled={switchLocked}
            style={({ pressed }) => [styles.newChat, (pressed || switchLocked) && { opacity: switchLocked ? 0.4 : 0.8 }]}
            accessibilityRole="button"
          >
            <Ionicons name="add" size={20} color={colors.onAccent} />
            <Text style={styles.newChatText}>New chat</Text>
          </Pressable>
          <View style={styles.search}>
            <Ionicons name="search" size={16} color={colors.textMuted} />
            <TextInput
              style={styles.searchInput}
              value={query}
              onChangeText={setQuery}
              placeholder="Search chats"
              placeholderTextColor={colors.textMuted}
              returnKeyType="search"
              clearButtonMode="while-editing"
              accessibilityLabel="Search chats"
            />
          </View>
          <SectionList
            sections={sections}
            keyExtractor={(s) => s.id}
            stickySectionHeadersEnabled={false}
            refreshing={false}
            onRefresh={listSessions}
            renderSectionHeader={({ section }) => <Text style={styles.section}>{section.title}</Text>}
            renderItem={({ item }) => {
              const current = item.id === sessionId;
              const statusLabel = item.waiting
                ? (item.status || 'Waiting for approval')
                : item.running
                  ? (item.status || 'Waiting for response…')
                  : null;
              return (
                <Pressable
                  onPress={() => pick(item.id)}
                  onLongPress={() => {
                    void Haptics.selectionAsync();
                    pinSession(item.id, !item.pinned);
                  }}
                  accessibilityHint={item.pinned ? 'Long press to unpin' : 'Long press to pin'}
                  disabled={switchLocked && !current}
                  style={({ pressed }) => [styles.row, current && styles.current, pressed && styles.pressed, switchLocked && !current && styles.disabled]}
                  accessibilityRole="button"
                  accessibilityState={{ selected: current, disabled: switchLocked && !current }}
                >
                  {current && <View style={styles.bar} />}
                  {item.waiting ? (
                    <Ionicons name="hand-left-outline" size={14} color={colors.warning} />
                  ) : item.running ? (
                    <ActivityIndicator size="small" color={colors.accent} style={styles.rowSpinner} />
                  ) : item.unread ? (
                    <View style={styles.unreadDot} />
                  ) : null}
                  <View style={styles.rowBody}>
                    <View style={styles.rowTitleLine}>
                      {item.pinned && <Ionicons name="pin" size={12} color={colors.accent} />}
                      <Text style={styles.rowTitle} numberOfLines={1}>{item.title}</Text>
                    </View>
                    {(statusLabel || (item.engine && item.engine !== 'claude')) && (
                      <Text
                        style={[styles.rowStatus, item.waiting && { color: colors.warning }, item.running && !item.waiting && { color: colors.accent }]}
                        numberOfLines={1}
                      >
                        {statusLabel ?? item.engine}
                      </Text>
                    )}
                  </View>
                  <Text style={styles.rowMeta}>{when(item.timestamp)}</Text>
                </Pressable>
              );
            }}
            ListEmptyComponent={
              <EmptyState
                icon={query ? 'search' : 'chatbubbles'}
                title={query ? 'Nothing matches' : 'No chats yet'}
                body={query ? 'Try other words.' : 'Your conversations in this folder will show up here.'}
              />
            }
            initialNumToRender={20}
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={styles.list}
          />
          {switchLocked && <Text style={styles.hint}>Stop Claude to switch chats.</Text>}

          <View style={styles.prefs}>
            <View style={styles.prefHead}>
              <Ionicons name="color-palette-outline" size={14} color={colors.accent} />
              <Text style={styles.prefTitle} numberOfLines={1}>Theme · {preference === 'follow' ? label : preference}</Text>
            </View>
            <View style={styles.seg}>
              {THEME_PREFS.map((p) => {
                const on = preference === p.id;
                return (
                  <Pressable key={p.id} onPress={() => setThemePreference(p.id)} style={[styles.segBtn, on && styles.segOn]} accessibilityRole="button" accessibilityState={{ selected: on }}>
                    <Text style={[styles.segText, on && styles.segTextOn]}>{p.label}</Text>
                  </Pressable>
                );
              })}
            </View>
            <View style={styles.toggleRow}>
              <Pressable
                onPress={() => updateNotificationPrefs({ turnDone: !notif.turnDone })}
                style={[styles.chip, notif.turnDone && styles.chipOn]}
                accessibilityRole="switch"
                accessibilityState={{ checked: notif.turnDone }}
              >
                <Ionicons name={notif.turnDone ? 'notifications' : 'notifications-off-outline'} size={13} color={notif.turnDone ? colors.accent : colors.textMuted} />
                <Text style={[styles.chipText, notif.turnDone && styles.chipTextOn]}>Done alerts</Text>
              </Pressable>
              <Pressable
                onPress={() => updateNotificationPrefs({ pushEnabled: !notif.pushEnabled }, registerPushToken)}
                style={[styles.chip, notif.pushEnabled && styles.chipOn]}
                accessibilityRole="switch"
                accessibilityState={{ checked: notif.pushEnabled }}
              >
                <Ionicons name="phone-portrait-outline" size={13} color={notif.pushEnabled ? colors.accent : colors.textMuted} />
                <Text style={[styles.chipText, notif.pushEnabled && styles.chipTextOn]}>Lock push</Text>
              </Pressable>
            </View>
            <View style={styles.updateRow}>
              <Text style={styles.updateMeta} numberOfLines={1}>
                {channelLabel} · {shortUpdateId}
              </Text>
              <Pressable onPress={checkUpdate} style={styles.updateBtn} accessibilityRole="button">
                {updateState === 'checking' || updateState === 'downloading' ? (
                  <ActivityIndicator size="small" color={colors.accent} />
                ) : (
                  <Text style={styles.updateBtnText}>
                    {updateState === 'latest' ? 'Up to date' : updateState === 'error' ? 'Retry update' : 'Check update'}
                  </Text>
                )}
              </Pressable>
            </View>
          </View>
        </SafeAreaView>
        <Pressable style={styles.scrim} onPress={close} accessibilityLabel="Close chats" />
      </View>
    </Modal>
  );
}

/** Pinned chats first (as on the Mac), then the rest by day. */
function group(sessions: SessionSummary[]) {
  const pinned = sessions.filter((s) => s.pinned);
  const rest = byDay(sessions.filter((s) => !s.pinned));
  return pinned.length ? [{ title: 'Pinned', data: pinned }, ...rest] : rest;
}

function byDay(sessions: SessionSummary[]) {
  const day = 86_400;
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const start = today.getTime() / 1000;
  const buckets: [string, (t: number) => boolean][] = [
    ['Today', (t) => t >= start],
    ['Yesterday', (t) => t >= start - day],
    ['Previous 7 days', (t) => t >= start - 7 * day],
    ['Previous 30 days', (t) => t >= start - 30 * day],
    ['Older', () => true],
  ];
  const out: { title: string; data: SessionSummary[] }[] = [];
  for (const s of sessions) {
    const title = buckets.find(([, test]) => test(s.timestamp))![0];
    if (out[out.length - 1]?.title !== title) out.push({ title, data: [] });
    out[out.length - 1].data.push(s);
  }
  return out;
}

function when(seconds: number) {
  const d = new Date(seconds * 1000);
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay ? d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : d.toLocaleDateString();
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  overlay: { flex: 1, flexDirection: 'row' },
  drawer: { width: '84%', maxWidth: 360, backgroundColor: colors.sidebar, borderTopRightRadius: scaledRadius(radius.xl, shape), borderBottomRightRadius: scaledRadius(radius.xl, shape), paddingHorizontal: space.md, paddingTop: space.md, ...softShadow(shape, isDark, 2) },
  scrim: { flex: 1, backgroundColor: colors.scrim },
  newChat: { flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: space.sm, minHeight: 48, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.accentFill, ...buttonFrame(colors, shape) },
  newChatText: { color: colors.onAccent, fontSize: 16, ...font('800') },
  search: { flexDirection: 'row', alignItems: 'center', gap: space.sm, height: 44, marginTop: space.md, paddingHorizontal: space.md, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.card },
  searchInput: { flex: 1, color: colors.foreground, fontSize: 15, paddingVertical: 0, ...font('400') },
  list: { paddingBottom: space.md, flexGrow: 1 },
  section: { color: colors.textMuted, fontSize: 13, paddingHorizontal: space.sm, paddingTop: space.lg, paddingBottom: space.xs, ...font('800') },
  row: { flexDirection: 'row', alignItems: 'center', gap: space.sm, minHeight: 52, paddingVertical: 8, paddingHorizontal: space.md, borderRadius: scaledRadius(radius.md, shape) },
  current: { backgroundColor: colors.accentSoft },
  bar: { position: 'absolute', left: 0, top: 14, bottom: 14, width: 4, borderRadius: 2, backgroundColor: colors.accent },
  pressed: { backgroundColor: colors.raised },
  disabled: { opacity: 0.45 },
  rowSpinner: { transform: [{ scale: 0.75 }] },
  unreadDot: { width: 8, height: 8, borderRadius: 4, backgroundColor: colors.accent },
  rowBody: { flex: 1, gap: 1 },
  rowTitleLine: { flexDirection: 'row', alignItems: 'center', gap: 4 },
  rowTitle: { flexShrink: 1, color: colors.foreground, fontSize: 15, ...font('600') },
  rowStatus: { color: colors.textMuted, fontSize: 12, ...font('600') },
  rowMeta: { color: colors.textMuted, fontSize: 12, ...font('400') },
  empty: { color: colors.mutedForeground, fontSize: 14, textAlign: 'center', marginTop: space.xl },
  hint: { color: colors.mutedForeground, fontSize: 13, textAlign: 'center', paddingVertical: space.sm, ...font('600') },
  prefs: { marginHorizontal: -space.xs, marginBottom: space.sm, padding: space.md, borderRadius: scaledRadius(radius.lg, shape), backgroundColor: colors.card, gap: space.sm },
  prefHead: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  prefTitle: { flex: 1, color: colors.mutedForeground, fontSize: 13, ...font('700') },
  seg: { flexDirection: 'row', backgroundColor: colors.raised, borderRadius: scaledRadius(radius.pill, shape), padding: 3 },
  segBtn: { flex: 1, minHeight: 36, alignItems: 'center', justifyContent: 'center', borderRadius: scaledRadius(radius.pill, shape) },
  segOn: { backgroundColor: isDark ? colors.borderStrong : colors.card, ...softShadow(shape, isDark) },
  segText: { color: colors.mutedForeground, fontSize: 13, ...font('600') },
  segTextOn: { color: colors.foreground, ...font('800') },
  toggleRow: { flexDirection: 'row', gap: space.xs },
  chip: { flex: 1, flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 5, minHeight: 40, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.raised },
  chipOn: { backgroundColor: colors.accentSoft },
  chipText: { color: colors.textMuted, fontSize: 12, ...font('600') },
  chipTextOn: { color: colors.accent, ...font('800') },
  updateRow: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: space.xs, paddingTop: 2 },
  updateMeta: { flex: 1, color: colors.textMuted, fontSize: 12, ...font('400') },
  updateBtn: { minHeight: 36, paddingHorizontal: space.md, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.accentSoft, alignItems: 'center', justifyContent: 'center' },
  updateBtnText: { color: colors.accent, fontSize: 12, ...font('800') },
});
