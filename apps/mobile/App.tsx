import { Ionicons } from '@expo/vector-icons';
import { Nunito_400Regular, Nunito_600SemiBold, Nunito_700Bold, Nunito_800ExtraBold, useFonts } from '@expo-google-fonts/nunito';
import { StatusBar } from 'expo-status-bar';
import { useEffect, useMemo, useState } from 'react';
import { AppState, Linking, Pressable, StyleSheet, Text, View } from 'react-native';
import { SafeAreaProvider, SafeAreaView, useSafeAreaInsets } from 'react-native-safe-area-context';
import * as Clipboard from 'expo-clipboard';
import { getBridgeState, newChat, openSession, pair, parsePairUrl, pinSession, registerPushToken, restorePairing, resume, sendAppState, sendChat, setCwd, useBridge } from './src/bridge';
import { ConnectionBanner } from './src/components/ConnectionBanner';
import { Sheet } from './src/components/Sheet';
import { PressableScale } from './src/components/ui';
import { initNotifications, setActiveTab } from './src/notifications';
import { ChatScreen } from './src/screens/ChatScreen';
import { FolderScreen } from './src/screens/FolderScreen';
import { HistoryDrawer } from './src/screens/HistoryDrawer';
import { PairScreen } from './src/screens/PairScreen';
import { PrScreen } from './src/screens/PrScreen';
import { TerminalScreen } from './src/screens/TerminalScreen';
import { startLiveActivities } from './src/liveActivity';
import { font, radius, restoreTheme, scaledRadius, softShadow, space, ThemeColors, ThemeShape, useTheme } from './src/theme';
import { takePendingAsk, widgetAction } from './src/widgets';

const allTabs = [
  { key: 'chat', label: 'Chat', icon: 'chatbubbles' },
  { key: 'prs', label: 'PRs', icon: 'git-pull-request' },
  { key: 'terminal', label: 'Terminal', icon: 'terminal' },
  { key: 'folder', label: 'Folder', icon: 'folder' },
] as const;
type Tab = (typeof allTabs)[number]['key'];

export default function App() {
  const { pairing, status, hostname, cwd, sessions, sessionId, busy, liveSession, scope } = useBridge();
  const anyWaiting = sessions.some((s) => s.waiting);
  const anyRunning = sessions.some((s) => s.running);
  const newChatDisabled = busy && !liveSession;
  const { colors, shape, isDark } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const [fontsReady] = useFonts({ Nunito_400Regular, Nunito_600SemiBold, Nunito_700Bold, Nunito_800ExtraBold });
  const [tab, setTab] = useState<Tab>('chat');
  const [drawer, setDrawer] = useState(false);
  const [titleMenu, setTitleMenu] = useState(false);

  useEffect(() => {
    setActiveTab(tab);
  }, [tab]);

  // Shell commands need Full Access on the Mac.
  const shown = scope === 'full' ? allTabs : allTabs.filter((t) => t.key !== 'terminal');
  useEffect(() => {
    if (tab === 'terminal' && scope !== 'full') setTab('chat');
  }, [scope, tab]);

  useEffect(() => {
    restoreTheme();
    restorePairing();
    let cleanupNotif: (() => void) | undefined;
    initNotifications(
      (targetSessionId) => {
        setTab('chat');
        if (targetSessionId) openSession(targetSessionId);
      },
      (token, privacyMode) => {
        registerPushToken(token, privacyMode);
      },
    ).then((fn) => {
      cleanupNotif = fn;
    });
    // A widget button, or "Ask Korupsi" in Siri: a message for the Mac.
    const ask = (text: string, folder?: string) => {
      setTab('chat');
      if (folder && folder !== getBridgeState().cwd) setCwd(folder);
      sendChat(text);
    };
    const onUrl = (url?: string | null) => {
      // A pairing QR scanned with the system Camera opens the app here.
      const pairing = url ? parsePairUrl(url) : null;
      if (pairing) return void pair(pairing);
      const action = url ? widgetAction(url) : null;
      if (action?.send) ask(action.send, action.folder);
      else if (url?.startsWith('korupsi://')) setTab('chat');
    };
    // The intent saves the message just as the app opens: look twice.
    const checkSiri = () => {
      const text = takePendingAsk();
      if (text) ask(text);
    };
    Linking.getInitialURL().then(onUrl);
    const link = Linking.addEventListener('url', (e) => onUrl(e.url));
    checkSiri();
    const siriLater = setTimeout(checkSiri, 1200);
    const stopLive = startLiveActivities();
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'active') {
        resume();
        checkSiri();
        setTimeout(checkSiri, 1200);
      } else sendAppState(false);
    });
    return () => {
      sub.remove();
      link.remove();
      clearTimeout(siriLater);
      stopLive();
      cleanupNotif?.();
    };
  }, []);

  const folder = cwd.split('/').filter(Boolean).pop() ?? cwd;
  const title =
    tab === 'chat' ? sessions.find((s) => s.id === sessionId)?.title ?? (sessionId ? 'Chat' : 'New chat')
    : tab === 'prs' ? 'Pull requests' : tab === 'terminal' ? 'Terminal' : 'Folder';
  const current = sessions.find((s) => s.id === sessionId);
  // The title's menu: pin the open chat like the Mac's sidebar does.
  const titleOptions = current
    ? [
        { id: 'pin', label: current.pinned ? 'Unpin chat' : 'Pin chat', icon: current.pinned ? 'pin' : 'pin-outline' },
        { id: 'copy', label: 'Copy title', icon: 'copy-outline' },
      ]
    : [];
  const onTitleMenu = (id: string) => {
    if (!current) return;
    if (id === 'pin') pinSession(current.id, !current.pinned);
    else if (id === 'copy') void Clipboard.setStringAsync(current.title);
  };
  const where = status === 'connected' ? `${hostname || pairing?.name} · ${folder}` : status === 'connecting' ? 'Connecting…' : status === 'rejected' ? 'Not paired' : 'Offline';

  const statusTone = status === 'connected' ? colors.green : status === 'connecting' ? colors.warning : colors.destructive;

  // The splash stays until Nunito is in (a moment, it's bundled).
  if (!fontsReady) return null;

  return (
    <SafeAreaProvider>
      <StatusBar style={isDark ? 'light' : 'dark'} />
      {!pairing ? (
        <PairScreen />
      ) : (
        <SafeAreaView style={styles.root} edges={['top']}>
          <View style={styles.header}>
            {tab === 'chat' ? (
              <PressableScale onPress={() => setDrawer(true)} style={styles.headerButton} accessibilityLabel={anyWaiting ? 'Chats, one is waiting for you' : 'Chats'} accessibilityRole="button">
                <Ionicons name="menu" size={22} color={colors.foreground} />
                {(anyWaiting || anyRunning) && (
                  <View style={[styles.badgeDot, { backgroundColor: anyWaiting ? colors.warning : colors.accent }]} />
                )}
              </PressableScale>
            ) : (
              <View style={styles.headerSpacer} />
            )}
            <Pressable
              style={styles.headerText}
              onPress={() => setTitleMenu(true)}
              disabled={tab !== 'chat' || !current}
              accessibilityRole="button"
              accessibilityLabel={`${title}, ${where}${tab === 'chat' && current ? ', chat menu' : ''}`}
            >
              <View style={styles.titleRow}>
                {tab === 'chat' && current?.pinned && <Ionicons name="pin" size={14} color={colors.accent} />}
                <Text style={styles.title} numberOfLines={1}>{title}</Text>
                {tab === 'chat' && current && <Ionicons name="chevron-down" size={14} color={colors.textMuted} />}
              </View>
              <View style={styles.where}>
                <View style={[styles.dot, { backgroundColor: statusTone }]} />
                <Text style={styles.whereText} numberOfLines={1}>{where}</Text>
              </View>
            </Pressable>
            {tab === 'chat' ? (
              <PressableScale onPress={newChat} disabled={newChatDisabled} style={[styles.headerButton, styles.newChat]} accessibilityLabel="New chat" accessibilityRole="button">
                <Ionicons name="add" size={24} color={colors.onAccent} />
              </PressableScale>
            ) : (
              <View style={styles.headerSpacer} />
            )}
          </View>

          <ConnectionBanner />
          <View style={styles.body}>
            {tab === 'chat' && <ChatScreen />}
            {tab === 'prs' && <PrScreen />}
            {tab === 'terminal' && <TerminalScreen />}
            {tab === 'folder' && <FolderScreen />}
          </View>

          <TabBar tabs={shown} tab={tab} onChange={setTab} styles={styles} colors={colors} />
          <HistoryDrawer visible={drawer} onClose={() => setDrawer(false)} />
          <Sheet visible={titleMenu} title={current?.title} options={titleOptions} onSelect={onTitleMenu} onClose={() => setTitleMenu(false)} />
        </SafeAreaView>
      )}
    </SafeAreaProvider>
  );
}

function TabBar({ tabs, tab, onChange, styles, colors }: { tabs: readonly (typeof allTabs)[number][]; tab: Tab; onChange: (t: Tab) => void; styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const insets = useSafeAreaInsets();
  return (
    <View style={[styles.tabBar, { paddingBottom: Math.max(insets.bottom, space.sm) }]} accessibilityRole="tablist">
      {tabs.map((t) => {
        const active = t.key === tab;
        return (
          <Pressable key={t.key} onPress={() => onChange(t.key)} style={styles.tab} accessibilityRole="tab" accessibilityLabel={t.label} accessibilityState={{ selected: active }}>
            <View style={[styles.tabIcon, active && styles.tabIconOn]}>
              <Ionicons name={active ? t.icon : (`${t.icon}-outline` as any)} size={21} color={active ? colors.accent : colors.textMuted} />
            </View>
            <Text style={[styles.tabLabel, active && styles.tabLabelOn]}>{t.label}</Text>
          </Pressable>
        );
      })}
    </View>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  root: { flex: 1, backgroundColor: colors.background },
  header: { flexDirection: 'row', alignItems: 'center', gap: space.xs, paddingHorizontal: space.md, paddingTop: space.xs, paddingBottom: space.sm, backgroundColor: colors.background },
  headerButton: { width: 44, height: 44, borderRadius: scaledRadius(radius.pill, shape), alignItems: 'center', justifyContent: 'center', backgroundColor: colors.card, ...softShadow(shape, isDark) },
  headerSpacer: { width: 44, height: 44 },
  newChat: { backgroundColor: colors.accentFill },
  badgeDot: { position: 'absolute', top: 9, right: 9, width: 10, height: 10, borderRadius: 5, borderWidth: 2, borderColor: colors.card },
  headerText: { flex: 1, alignItems: 'center', minWidth: 0, minHeight: 44, justifyContent: 'center' },
  titleRow: { flexDirection: 'row', alignItems: 'center', gap: 4, maxWidth: '100%' },
  title: { color: colors.foreground, fontSize: 17, flexShrink: 1, ...font('800') },
  where: { flexDirection: 'row', alignItems: 'center', gap: 6, maxWidth: '100%', marginTop: 2 },
  dot: { width: 8, height: 8, borderRadius: 4 },
  whereText: { color: colors.textMuted, fontSize: 12, flexShrink: 1, ...font('600') },
  body: { flex: 1, backgroundColor: colors.background },
  tabBar: { flexDirection: 'row', backgroundColor: colors.card, borderTopLeftRadius: scaledRadius(radius.xl, shape), borderTopRightRadius: scaledRadius(radius.xl, shape), paddingTop: space.sm, paddingHorizontal: space.sm, ...softShadow(shape, isDark, 2) },
  tab: { flex: 1, minHeight: 52, alignItems: 'center', justifyContent: 'center', gap: 3 },
  tabIcon: { width: 56, height: 30, borderRadius: scaledRadius(radius.pill, shape), alignItems: 'center', justifyContent: 'center' },
  tabIconOn: { backgroundColor: colors.accentSoft },
  tabLabel: { color: colors.textMuted, fontSize: 12, ...font('600') },
  tabLabelOn: { color: colors.accent, ...font('800') },
});
