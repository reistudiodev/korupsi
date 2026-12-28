import { Ionicons } from '@expo/vector-icons';
import * as DocumentPicker from 'expo-document-picker';
import { File } from 'expo-file-system';
import * as ImagePicker from 'expo-image-picker';
import { memo, useMemo, useRef, useState } from 'react';
import { ActivityIndicator, Alert, FlatList, Image, Platform, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { answerPermission, Attachment, ChatItem, interrupt, loadEarlier, MODELS, MODES, sendChat, setMode, setModel, useBridge } from '../bridge';
import { Markdown } from '../components/Markdown';
import { Sheet } from '../components/Sheet';
import { useKeyboardInset } from '../components/useKeyboardInset';
import { hasWave20Native } from '../../modules/korupsi-live';
import { EmptyState, IconBubble, PressableScale } from '../components/ui';
import { font, mono, radius, scaledRadius, softShadow, space, ThemeColors, ThemeShape, useTheme } from '../theme';

const MAX_UPLOAD = 5 * 1024 * 1024;
/** Videos from the shutter stay short and low quality so they fit in one message. */
const MAX_VIDEO_SECONDS = 20;
/** Starters on an empty chat: tapping one fills the box, to edit or send. */
const STARTERS = [
  { icon: 'compass-outline', text: 'Give me a tour of this project' },
  { icon: 'bug-outline', text: 'Find and fix a bug' },
  { icon: 'flask-outline', text: 'Write tests for the latest changes' },
];
// An older Mac app doesn't say which modes it has; offer the usual ones.
const FALLBACK_MODES = ['manual', 'acceptEdits', 'plan', 'auto'];

type Picked = { uri: string; name: string; mimeType: string; size?: number | null };

export function ChatScreen() {
  const { chat, busy, waiting: remoteWaiting, statusText, status, model, permissionMode, permissionModes, historyMore, loadingMore } = useBridge();
  const { colors, shape, isDark } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const [text, setText] = useState('');
  const input = useRef<React.ComponentRef<typeof TextInput>>(null);
  const [files, setFiles] = useState<Attachment[]>([]);
  const [sheet, setSheet] = useState<'model' | 'mode' | 'attach' | null>(null);
  // Newest first in an inverted list: it starts at the bottom and stays
  // there as messages arrive, without scrolling a long chat.
  const items = useMemo(() => [...chat].reverse(), [chat]);
  const waiting = remoteWaiting || chat.some((c) => c.kind === 'permission' && !c.answer);
  const root = useRef<React.ComponentRef<typeof View>>(null);
  const inset = useKeyboardInset(root);
  const canSend = (!!text.trim() || files.length > 0) && status === 'connected';
  const modes = (permissionModes.length ? permissionModes : FALLBACK_MODES).filter((m) => MODES[m]);
  const mode = MODES[permissionMode];

  const submit = () => {
    if (!canSend || busy) return;
    sendChat(text.trim(), files);
    setText('');
    setFiles([]);
  };

  const add = async (picked: Picked[]) => {
    const total = [...files.map((f) => f.data.length * 0.75), ...picked.map((p) => p.size ?? 0)].reduce((a, b) => a + b, 0);
    if (total > MAX_UPLOAD) {
      const video = picked.some((p) => p.mimeType.startsWith('video/'));
      return Alert.alert('Too large', video ? `Attachments can be up to 5 MB per message. Try a shorter video (under ${MAX_VIDEO_SECONDS} seconds).` : 'Attachments can be up to 5 MB per message.');
    }
    try {
      const read = await Promise.all(picked.map(async (p) => ({ ...p, data: await new File(p.uri).base64() })));
      setFiles((f) => [...f, ...read]);
    } catch (e) {
      Alert.alert("Couldn't read the file", String(e));
    }
  };

  const fromImages = (res: ImagePicker.ImagePickerResult) => {
    if (res.canceled) return;
    add(res.assets.map((a, i) => {
      const video = a.type === 'video';
      const fallback = video ? `video-${i + 1}.${Platform.OS === 'ios' ? 'mov' : 'mp4'}` : `photo-${i + 1}.jpg`;
      const mime = a.mimeType ?? (video ? (Platform.OS === 'ios' ? 'video/quicktime' : 'video/mp4') : 'image/jpeg');
      return { uri: a.uri, name: a.fileName ?? fallback, mimeType: mime, size: a.fileSize };
    }));
  };

  const pick = async (source: string) => {
    if (source === 'library') {
      fromImages(await ImagePicker.launchImageLibraryAsync({ mediaTypes: ['images', 'videos'], quality: 0.7, allowsMultipleSelection: true, videoMaxDuration: MAX_VIDEO_SECONDS }));
    } else if (source === 'camera') {
      const { granted } = await ImagePicker.requestCameraPermissionsAsync();
      if (!granted) return Alert.alert('Camera access is off', 'Allow camera access for Korupsi in Settings to take a photo.');
      fromImages(await ImagePicker.launchCameraAsync({ mediaTypes: ['images'], quality: 0.7 }));
    } else if (source === 'video') {
      // With sound: the system camera asks for the microphone itself.
      const cam = await ImagePicker.requestCameraPermissionsAsync();
      if (!cam.granted) return Alert.alert('Camera access is off', 'Allow camera access for Korupsi in Settings to record a video.');
      fromImages(await ImagePicker.launchCameraAsync({
        mediaTypes: ['videos'],
        videoMaxDuration: MAX_VIDEO_SECONDS,
        videoQuality: ImagePicker.UIImagePickerControllerQualityType.Low,
      }));
    } else {
      const res = await DocumentPicker.getDocumentAsync({ multiple: true, copyToCacheDirectory: true });
      if (res.canceled) return;
      add(res.assets.map((a) => ({ uri: a.uri, name: a.name, mimeType: a.mimeType ?? 'application/octet-stream', size: a.size })));
    }
  };

  return (
    <View ref={root} style={[styles.root, { paddingBottom: inset }]}>
      {chat.length === 0 ? (
        <ScrollView contentContainerStyle={styles.emptyScroll} keyboardShouldPersistTaps="handled">
          <EmptyState icon="sparkles" title="Hi! What shall we build?" body="Claude works on your Mac, in the folder shown above. Pick a starter or type your own.">
            {STARTERS.map((st) => (
              <PressableScale
                key={st.text}
                onPress={() => {
                  setText(st.text);
                  input.current?.focus();
                }}
                style={styles.starter}
                accessibilityRole="button"
                accessibilityHint="Puts this in the message box"
              >
                <Ionicons name={st.icon as any} size={18} color={colors.accent} />
                <Text style={styles.starterText}>{st.text}</Text>
              </PressableScale>
            ))}
          </EmptyState>
        </ScrollView>
      ) : (
        <FlatList
          inverted
          data={items}
          keyExtractor={(i) => i.id}
          renderItem={({ item }) => <Row item={item} styles={styles} colors={colors} />}
          contentContainerStyle={styles.list}
          // Inverted: the footer sits above the oldest message.
          ListFooterComponent={historyMore ? (
            <Pressable onPress={loadEarlier} disabled={loadingMore} style={styles.earlier} accessibilityRole="button" accessibilityLabel="Show earlier messages">
              {loadingMore ? <ActivityIndicator size="small" color={colors.accent} /> : <Text style={styles.earlierText}>Show earlier messages</Text>}
            </Pressable>
          ) : undefined}
          initialNumToRender={15}
          maxToRenderPerBatch={10}
          windowSize={9}
          keyboardDismissMode="interactive"
          keyboardShouldPersistTaps="handled"
        />
      )}
      {(busy || waiting) && (
        <View style={styles.working} accessibilityLiveRegion="polite">
          {waiting ? <Ionicons name="hand-left-outline" size={14} color={colors.warning} /> : <ActivityIndicator color={colors.accent} size="small" />}
          <Text style={styles.workingText}>{statusText || (waiting ? 'Claude needs your answer' : 'Claude is working…')}</Text>
        </View>
      )}

      <View style={styles.composer}>
        {files.length > 0 && (
          <ScrollView horizontal contentContainerStyle={styles.files} showsHorizontalScrollIndicator={false} keyboardShouldPersistTaps="handled">
            {files.map((f, i) => (
              <View key={f.uri + i} style={styles.file}>
                {f.mimeType.startsWith('image/') ? (
                  <Image source={{ uri: f.uri }} style={styles.thumb} />
                ) : f.mimeType.startsWith('video/') ? (
                  <Ionicons name="videocam-outline" size={16} color={colors.mutedForeground} />
                ) : (
                  <Ionicons name="document-outline" size={16} color={colors.mutedForeground} />
                )}
                <Text style={styles.fileName} numberOfLines={1}>{f.name}</Text>
                <Pressable onPress={() => setFiles(files.filter((_, j) => j !== i))} hitSlop={10} accessibilityLabel={`Remove ${f.name}`} accessibilityRole="button">
                  <Ionicons name="close" size={16} color={colors.mutedForeground} />
                </Pressable>
              </View>
            ))}
          </ScrollView>
        )}
        <TextInput
          ref={input}
          style={styles.input}
          value={text}
          onChangeText={setText}
          placeholder={status === 'connected' ? 'Message Claude' : 'Waiting for your Mac…'}
          placeholderTextColor={colors.textMuted}
          multiline
          accessibilityLabel="Message"
        />
        <View style={styles.controls}>
          <PressableScale onPress={() => setSheet('attach')} style={styles.round} accessibilityLabel="Attach photo, video or file" accessibilityRole="button">
            <Ionicons name="add" size={22} color={colors.accent} />
          </PressableScale>
          <Pill icon="sparkles-outline" label={MODELS.find((m) => m.id === model)?.label ?? model} onPress={() => setSheet('model')} a11y="Model" styles={styles} colors={colors} />
          {mode && <Pill icon={mode.icon} label={mode.short} onPress={() => setSheet('mode')} a11y="Mode" accent styles={styles} colors={colors} />}
          <View style={styles.spacer} />
          {busy ? (
            <PressableScale onPress={interrupt} style={[styles.send, styles.stop]} accessibilityLabel="Stop Claude" accessibilityRole="button">
              <Ionicons name="stop" size={16} color={colors.destructive} />
            </PressableScale>
          ) : (
            <PressableScale onPress={submit} disabled={!canSend} style={[styles.send, !canSend && styles.sendOff]} accessibilityLabel="Send" accessibilityRole="button">
              <Ionicons name="arrow-up" size={20} color={canSend ? colors.onAccent : colors.textMuted} />
            </PressableScale>
          )}
        </View>
      </View>

      <Sheet
        visible={sheet === 'attach'}
        options={[
          { id: 'library', label: 'Photo library', icon: 'images-outline' },
          { id: 'camera', label: 'Take photo', icon: 'camera-outline' },
          // Older iOS builds lack the microphone permission: recording would crash.
          ...(Platform.OS !== 'ios' || hasWave20Native ? [{ id: 'video', label: 'Record video', icon: 'videocam-outline' }] : []),
          { id: 'files', label: 'Files', icon: 'document-outline' },
        ]}
        onSelect={pick}
        onClose={() => setSheet(null)}
      />
      <Sheet
        visible={sheet === 'model'}
        title="Model"
        options={MODELS.map((m) => ({ id: m.id, label: m.label }))}
        selected={model}
        onSelect={setModel}
        onClose={() => setSheet(null)}
      />
      <Sheet
        visible={sheet === 'mode'}
        title="Mode"
        options={modes.map((m) => ({ id: m, label: MODES[m].label, hint: MODES[m].hint, icon: MODES[m].icon }))}
        selected={permissionMode}
        onSelect={setMode}
        onClose={() => setSheet(null)}
      />
    </View>
  );
}

function Pill({ icon, label, onPress, a11y, accent, styles, colors }: { icon: string; label: string; onPress: () => void; a11y: string; accent?: boolean; styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const color = accent ? colors.accent : colors.mutedForeground;
  return (
    <PressableScale onPress={onPress} style={[styles.pill, accent && styles.pillAccent]} hitSlop={{ top: 6, bottom: 6 }} accessibilityRole="button" accessibilityLabel={`${a11y}: ${label}`}>
      <Ionicons name={icon as any} size={14} color={color} />
      <Text style={[styles.pillText, { color }]} numberOfLines={1}>{label}</Text>
      <Ionicons name="chevron-down" size={12} color={color} />
    </PressableScale>
  );
}

const Row = memo(function Row({ item, styles, colors }: { item: ChatItem; styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const [open, setOpen] = useState(false);
  switch (item.kind) {
    case 'user':
      return (
        <View style={styles.user}>
          {!!item.text && <Text style={styles.text} selectable>{item.text}</Text>}
          {item.attachments?.map((name, i) => (
            <View key={name + i} style={styles.attached}>
              <Ionicons name="attach" size={14} color={colors.mutedForeground} />
              <Text style={styles.attachedName} numberOfLines={1}>{name}</Text>
            </View>
          ))}
        </View>
      );
    case 'assistant':
      return (
        <View style={styles.assistant}>
          <IconBubble name="sparkles" size={28} />
          <View style={styles.assistantBody}>
            <Markdown text={item.text} style={styles.text} />
          </View>
        </View>
      );
    case 'tool': {
      const pending = item.result === undefined;
      return (
        <Pressable onPress={() => setOpen(!open)} style={styles.tool} accessibilityRole="button" accessibilityLabel={`${item.name} ${item.summary}`} accessibilityState={{ expanded: open }}>
          <View style={styles.toolHead}>
            <Ionicons
              name={pending ? 'ellipsis-horizontal-circle-outline' : item.isError ? 'close-circle-outline' : 'checkmark-circle-outline'}
              size={16}
              color={pending ? colors.textMuted : item.isError ? colors.destructive : colors.green}
            />
            <Text style={styles.toolName}>{item.name}</Text>
            <Text style={styles.toolSummary} numberOfLines={1}>{item.summary}</Text>
          </View>
          {open && !!item.result && <Text style={styles.code} selectable numberOfLines={30}>{item.result}</Text>}
        </Pressable>
      );
    }
    case 'permission':
      return <PermissionCard item={item} styles={styles} colors={colors} />;
    case 'notice':
      return (
        <View style={[styles.notice, item.isError && styles.noticeError]}>
          {item.isError && <Ionicons name="alert-circle" size={15} color={colors.destructive} />}
          <Text style={[styles.noticeText, item.isError && { color: colors.destructive }]}>{item.text}</Text>
        </View>
      );
  }
});

/** Claude asking to use a tool: what it wants to do, and Allow / Deny. */
function PermissionCard({ item, styles, colors }: { item: Extract<ChatItem, { kind: 'permission' }>; styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const [open, setOpen] = useState(false);
  const plan = item.tool === 'ExitPlanMode';
  const { title, lines } = describe(item.tool, item.input);
  const shown = open ? lines : lines.slice(0, 8);
  return (
    <View style={styles.perm} accessibilityLiveRegion="polite">
      <View style={styles.permHead}>
        <IconBubble name={plan ? 'list' : 'hand-left'} size={32} tone="warning" />
        <View style={styles.permHeadText}>
          <Text style={styles.permKicker}>{plan ? 'Plan ready' : 'Claude asks'}</Text>
          <Text style={styles.permTitle} numberOfLines={2}>{plan ? 'Ready to start editing?' : title}</Text>
        </View>
      </View>
      {shown.length > 0 && (
        <View style={styles.diff}>
          {shown.map((l, i) => (
            <Text key={i} style={[styles.code, l.kind === 'del' && { color: colors.destructive }, l.kind === 'add' && { color: colors.green }, plan && styles.planText]} selectable>
              {l.text}
            </Text>
          ))}
        </View>
      )}
      {lines.length > 8 && (
        <Pressable onPress={() => setOpen(!open)} style={styles.more} accessibilityRole="button">
          <Text style={styles.moreText}>{open ? 'Show less' : `Show all ${lines.length} lines`}</Text>
        </Pressable>
      )}
      {item.answer ? (
        <View style={styles.answered}>
          <Ionicons
            name={item.answer === 'allowed' ? 'checkmark-circle' : item.answer === 'denied' ? 'close-circle' : 'remove-circle-outline'}
            size={16}
            color={item.answer === 'allowed' ? colors.green : colors.mutedForeground}
          />
          <Text style={styles.answeredText}>
            {item.answer === 'allowed' ? (plan ? 'Plan approved' : 'Allowed') : item.answer === 'denied' ? (plan ? 'Kept planning' : 'Denied') : 'No longer needed'}
          </Text>
        </View>
      ) : (
        <View style={styles.actions}>
          <PressableScale onPress={() => answerPermission(item.id, false)} style={styles.btn} accessibilityRole="button">
            <Text style={styles.btnText}>{plan ? 'Keep planning' : 'Deny'}</Text>
          </PressableScale>
          <PressableScale onPress={() => answerPermission(item.id, true)} style={[styles.btn, styles.btnPrimary]} accessibilityRole="button">
            <Ionicons name="checkmark" size={18} color={colors.onAccent} />
            <Text style={[styles.btnText, { color: colors.onAccent }]}>{plan ? 'Approve plan' : 'Allow'}</Text>
          </PressableScale>
        </View>
      )}
    </View>
  );
}

type Line = { kind: 'del' | 'add' | 'ctx'; text: string };

function describe(tool: string, input: any): { title: string; lines: Line[] } {
  const ctx = (s: unknown): Line[] => String(s ?? '').split('\n').slice(0, 200).map((text) => ({ kind: 'ctx', text }));
  const file = String(input.file_path ?? '').split('/').pop();
  switch (tool) {
    case 'ExitPlanMode':
      return { title: '', lines: ctx(input.plan) };
    case 'Bash':
      return { title: input.description ? `Run: ${input.description}?` : 'Run this command?', lines: ctx(`$ ${input.command ?? ''}`) };
    case 'Edit':
    case 'MultiEdit': {
      const edits = input.edits ?? [{ old_string: input.old_string, new_string: input.new_string }];
      const lines = edits.flatMap((e: any) => [
        ...String(e.old_string ?? '').split('\n').map((t) => ({ kind: 'del', text: `- ${t}` }) as Line),
        ...String(e.new_string ?? '').split('\n').map((t) => ({ kind: 'add', text: `+ ${t}` }) as Line),
      ]);
      return { title: `Allow edit to ${file}?`, lines: lines.slice(0, 200) };
    }
    case 'Write':
      return { title: `Allow writing ${file}?`, lines: ctx(input.content).map((l) => ({ kind: 'add', text: `+ ${l.text}` })) };
    default:
      return {
        title: `Allow ${tool}?`,
        lines: ctx(input.file_path ?? input.url ?? input.pattern ?? JSON.stringify(input, null, 2)),
      };
  }
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  root: { flex: 1, backgroundColor: colors.background },
  list: { paddingHorizontal: space.lg, paddingVertical: space.md, gap: space.lg },
  earlier: { alignSelf: 'center', minHeight: 40, paddingHorizontal: space.lg, justifyContent: 'center', borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.accentSoft },
  earlierText: { color: colors.accent, fontSize: 14, ...font('700') },
  emptyScroll: { flexGrow: 1 },
  starter: { flexDirection: 'row', alignItems: 'center', gap: space.md, minHeight: 52, paddingHorizontal: space.lg, borderRadius: scaledRadius(radius.md, shape), backgroundColor: colors.card, ...softShadow(shape, isDark) },
  starterText: { flex: 1, color: colors.foreground, fontSize: 15, ...font('600') },
  text: { color: colors.foreground, fontSize: 16, lineHeight: 24, ...font('400') },
  user: { alignSelf: 'flex-end', maxWidth: '85%', backgroundColor: colors.user, paddingHorizontal: space.lg, paddingVertical: space.md - 2, borderRadius: scaledRadius(radius.lg, shape), borderBottomRightRadius: scaledRadius(6, shape), gap: space.xs },
  assistant: { flexDirection: 'row', alignItems: 'flex-start', gap: space.sm },
  assistantBody: { flex: 1, minWidth: 0, paddingTop: 2 },
  attached: { flexDirection: 'row', alignItems: 'center', gap: space.xs },
  attachedName: { color: colors.mutedForeground, fontSize: 13, flexShrink: 1, ...font('600') },
  tool: { marginLeft: 36, backgroundColor: colors.raised, borderRadius: scaledRadius(radius.sm, shape), paddingHorizontal: space.md, paddingVertical: space.sm, gap: space.sm, minHeight: 44, justifyContent: 'center' },
  toolHead: { flexDirection: 'row', alignItems: 'center', gap: space.sm },
  toolName: { color: colors.foreground, fontSize: 13, ...font('700') },
  toolSummary: { flex: 1, color: colors.textMuted, fontFamily: mono, fontSize: 12 },
  code: { color: colors.mutedForeground, fontFamily: mono, fontSize: 12, lineHeight: 18 },
  planText: { fontSize: 15, lineHeight: 22, color: colors.foreground, ...font('400') },
  notice: { alignSelf: 'center', flexDirection: 'row', alignItems: 'center', gap: 6, maxWidth: '90%', paddingHorizontal: space.md, paddingVertical: 6, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.raised },
  noticeError: { backgroundColor: colors.dangerSoft },
  noticeText: { flexShrink: 1, color: colors.mutedForeground, fontSize: 13, textAlign: 'center', ...font('600') },
  perm: { backgroundColor: colors.card, borderRadius: scaledRadius(radius.lg, shape), borderWidth: 1.5, borderColor: colors.warningSoft, overflow: 'hidden', ...softShadow(shape, isDark, 2) },
  permHead: { flexDirection: 'row', alignItems: 'center', gap: space.md, paddingHorizontal: space.lg, paddingVertical: space.md, backgroundColor: colors.warningSoft },
  permHeadText: { flex: 1, gap: 1 },
  permKicker: { color: colors.warning, fontSize: 12, ...font('800') },
  permTitle: { color: colors.foreground, fontSize: 16, lineHeight: 21, ...font('700') },
  diff: { marginHorizontal: space.lg, marginTop: space.md, padding: space.md, backgroundColor: colors.rail, borderRadius: scaledRadius(radius.sm, shape) },
  more: { paddingHorizontal: space.lg, paddingTop: space.sm, minHeight: 44, justifyContent: 'center' },
  moreText: { color: colors.accent, fontSize: 14, ...font('700') },
  actions: { flexDirection: 'row', gap: space.sm, padding: space.lg },
  btn: { flex: 1, flexDirection: 'row', gap: 6, minHeight: 48, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.raised, alignItems: 'center', justifyContent: 'center' },
  btnPrimary: { backgroundColor: colors.accentFill },
  btnText: { color: colors.foreground, fontSize: 16, ...font('700') },
  answered: { flexDirection: 'row', alignItems: 'center', gap: space.sm, padding: space.lg },
  answeredText: { color: colors.mutedForeground, fontSize: 14, ...font('700') },
  working: { alignSelf: 'flex-start', flexDirection: 'row', alignItems: 'center', gap: space.sm, marginLeft: space.lg, marginBottom: space.xs, paddingHorizontal: space.md, paddingVertical: 6, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.accentSoft },
  workingText: { color: colors.accent, fontSize: 13, ...font('700') },
  composer: { marginHorizontal: space.md, marginTop: space.xs, marginBottom: space.sm, backgroundColor: colors.card, borderRadius: scaledRadius(radius.xl, shape), paddingHorizontal: space.sm, paddingTop: space.sm, paddingBottom: space.sm, ...softShadow(shape, isDark, 2) },
  files: { gap: space.sm, paddingHorizontal: space.xs, paddingBottom: space.sm },
  file: { flexDirection: 'row', alignItems: 'center', gap: space.sm, maxWidth: 180, paddingVertical: space.xs, paddingLeft: space.xs, paddingRight: space.sm, borderRadius: scaledRadius(radius.sm, shape), backgroundColor: colors.raised },
  thumb: { width: 30, height: 30, borderRadius: scaledRadius(8, shape) },
  fileName: { flexShrink: 1, color: colors.foreground, fontSize: 13, ...font('600') },
  input: { minHeight: 44, maxHeight: 140, paddingHorizontal: space.md, paddingTop: space.sm, paddingBottom: space.sm, color: colors.foreground, fontSize: 16, ...font('400') },
  controls: { flexDirection: 'row', alignItems: 'center', gap: space.xs },
  round: { width: 40, height: 40, borderRadius: 20, alignItems: 'center', justifyContent: 'center', backgroundColor: colors.accentSoft },
  pill: { flexDirection: 'row', alignItems: 'center', gap: 5, height: 36, maxWidth: 140, paddingHorizontal: space.md, borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.raised },
  pillAccent: { backgroundColor: colors.accentSoft },
  pillText: { fontSize: 13, flexShrink: 1, ...font('700') },
  spacer: { flex: 1 },
  send: { width: 44, height: 44, borderRadius: 22, backgroundColor: colors.accentFill, alignItems: 'center', justifyContent: 'center' },
  sendOff: { backgroundColor: colors.raised },
  stop: { backgroundColor: colors.dangerSoft },
});
