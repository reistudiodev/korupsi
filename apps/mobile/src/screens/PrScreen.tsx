// Pull request review on the phone: the folder's open PRs, one
// PR's checks and diff by file, and approve / request changes / comment.
// `gh` runs on the Mac, signed in there.
import { Ionicons } from '@expo/vector-icons';
import { useEffect, useMemo, useRef, useState } from 'react';
import { ActivityIndicator, FlatList, Linking, Modal, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { closePr, listPrs, openPr, PrCheck, PrFile, PrReviewAction, PrSummary, reviewPr, useBridge } from '../bridge';
import { Markdown } from '../components/Markdown';
import { EmptyState, IconBubble, PressableScale } from '../components/ui';
import { useKeyboardInset } from '../components/useKeyboardInset';
import { buttonFrame, font, hardShadow, mono, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

const DECISIONS: Record<string, { label: string; icon: string; tone: 'green' | 'destructive' | 'warning' }> = {
  APPROVED: { label: 'Approved', icon: 'checkmark-circle', tone: 'green' },
  CHANGES_REQUESTED: { label: 'Changes requested', icon: 'alert-circle', tone: 'destructive' },
  REVIEW_REQUIRED: { label: 'Review required', icon: 'eye-outline', tone: 'warning' },
};

export function PrScreen() {
  const { pr, status, cwd } = useBridge();
  const { colors, shape } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape), [colors, shape]);

  useEffect(() => {
    if (status === 'connected' && pr.list === null && !pr.loadingList) listPrs();
  }, [status, pr.list, pr.loadingList, cwd]);

  if (pr.detail || pr.loadingDetail !== null || pr.detailError) return <PrReview styles={styles} colors={colors} />;

  return (
    <FlatList
      data={pr.list ?? []}
      keyExtractor={(p) => String(p.number)}
      refreshing={pr.loadingList}
      onRefresh={listPrs}
      contentContainerStyle={styles.list}
      renderItem={({ item }) => <PrRow item={item} styles={styles} colors={colors} />}
      ListEmptyComponent={
        pr.loadingList || pr.list === null ? undefined : (
          <EmptyState
            icon={pr.listError ? 'warning' : 'git-pull-request'}
            tone={pr.listError ? 'warning' : 'accent'}
            title={pr.listError ? "Can't load pull requests" : 'All caught up'}
            body={pr.listError ?? 'No open pull requests in this folder’s repository. Pull down to refresh.'}
          />
        )
      }
    />
  );
}

function PrRow({ item, styles, colors }: { item: PrSummary; styles: Styles; colors: ThemeColors }) {
  const decision = DECISIONS[item.decision];
  return (
    <PressableScale onPress={() => openPr(item.number)} style={styles.row} accessibilityRole="button" accessibilityLabel={`#${item.number} ${item.title}`}>
      <IconBubble name="git-pull-request" size={36} tone={item.draft ? 'muted' : 'success'} />
      <View style={styles.rowBody}>
        <Text style={styles.rowTitle} numberOfLines={2}>{item.title}</Text>
        <Text style={styles.meta} numberOfLines={1}>
          #{item.number} · {item.author} · {item.head} → {item.base}
        </Text>
        <View style={styles.badges}>
          <Text style={[styles.count, { color: colors.green }]}>+{item.added}</Text>
          <Text style={[styles.count, { color: colors.destructive }]}>−{item.removed}</Text>
          {item.draft && <Text style={styles.badge}>Draft</Text>}
          {decision && <Text style={[styles.badge, { color: colors[decision.tone] }]}>{decision.label}</Text>}
        </View>
      </View>
      <Ionicons name="chevron-forward" size={16} color={colors.textMuted} />
    </PressableScale>
  );
}

function PrReview({ styles, colors }: { styles: Styles; colors: ThemeColors }) {
  const { pr, scope } = useBridge();
  const [compose, setCompose] = useState<PrReviewAction | null>(null);
  const d = pr.detail;
  const canReview = scope !== 'view';

  return (
    <View style={styles.root}>
      <View style={styles.bar}>
        <Pressable onPress={closePr} style={styles.back} accessibilityRole="button" accessibilityLabel="Back to pull requests">
          <Ionicons name="chevron-back" size={20} color={colors.accent} />
          <Text style={styles.backText}>Pull requests</Text>
        </Pressable>
        {d && (
          <Pressable onPress={() => d.url && Linking.openURL(d.url)} hitSlop={10} accessibilityRole="link" accessibilityLabel="Open on GitHub">
            <Ionicons name="open-outline" size={18} color={colors.mutedForeground} />
          </Pressable>
        )}
      </View>

      {!d ? (
        <View style={styles.empty}>
          {pr.detailError ? (
            <>
              <Ionicons name="warning-outline" size={30} color={colors.warning} />
              <Text style={styles.emptyText}>{pr.detailError}</Text>
            </>
          ) : (
            <ActivityIndicator color={colors.accent} />
          )}
        </View>
      ) : (
        <ScrollView contentContainerStyle={styles.detail}>
          <Text style={styles.prTitle} selectable>{d.title}</Text>
          <Text style={styles.meta}>
            #{d.number} · {d.author} · {d.head} → {d.base} {pr.loadingDetail !== null ? ' · refreshing…' : ''}
          </Text>
          <View style={styles.badges}>
            <Text style={[styles.count, { color: colors.green }]}>+{d.added}</Text>
            <Text style={[styles.count, { color: colors.destructive }]}>−{d.removed}</Text>
            {d.draft && <Text style={styles.badge}>Draft</Text>}
            {DECISIONS[d.decision] && <Text style={[styles.badge, { color: colors[DECISIONS[d.decision].tone] }]}>{DECISIONS[d.decision].label}</Text>}
            {d.mergeable === 'CONFLICTING' && <Text style={[styles.badge, { color: colors.destructive }]}>Conflicts</Text>}
          </View>

          {pr.reviewResult?.number === d.number && (
            <View style={[styles.result, { borderColor: pr.reviewResult.ok ? colors.green : colors.destructive }]} accessibilityLiveRegion="polite">
              <Ionicons name={pr.reviewResult.ok ? 'checkmark-circle' : 'alert-circle'} size={16} color={pr.reviewResult.ok ? colors.green : colors.destructive} />
              <Text style={styles.resultText}>{pr.reviewResult.message}</Text>
            </View>
          )}

          {d.checks.length > 0 && <Checks checks={d.checks} styles={styles} colors={colors} />}

          {!!d.body.trim() && (
            <View style={styles.card}>
              <Markdown text={d.body} />
            </View>
          )}

          <Text style={styles.section}>Files changed ({d.files.length})</Text>
          {d.files.map((f) => <FileDiff key={f.path} file={f} styles={styles} colors={colors} />)}
        </ScrollView>
      )}

      {d && canReview && (
        <View style={styles.actions}>
          <ActionButton label="Approve" icon="checkmark" tone={colors.green} soft={colors.successSoft} busy={pr.reviewing} onPress={() => setCompose('approve')} styles={styles} />
          <ActionButton label="Changes" icon="close" tone={colors.destructive} soft={colors.dangerSoft} busy={pr.reviewing} onPress={() => setCompose('request_changes')} styles={styles} />
          <ActionButton label="Comment" icon="chatbubble-outline" tone={colors.accent} soft={colors.accentSoft} busy={pr.reviewing} onPress={() => setCompose('comment')} styles={styles} />
        </View>
      )}
      {d && (
        <ReviewComposer
          action={compose}
          onClose={() => setCompose(null)}
          onSend={(action, body) => {
            reviewPr(d.number, action, body);
            setCompose(null);
          }}
          styles={styles}
          colors={colors}
        />
      )}
    </View>
  );
}

function Checks({ checks, styles, colors }: { checks: PrCheck[]; styles: Styles; colors: ThemeColors }) {
  const [open, setOpen] = useState(false);
  const failed = checks.filter((c) => c.state === 'fail').length;
  const pending = checks.filter((c) => c.state === 'pending').length;
  const summary = failed ? `${failed} failing` : pending ? `${pending} running` : 'All checks passed';
  const icon = (c: PrCheck) =>
    c.state === 'pass' ? ['checkmark-circle', colors.green] : c.state === 'fail' ? ['close-circle', colors.destructive] : c.state === 'pending' ? ['ellipse-outline', colors.warning] : ['remove-circle-outline', colors.textMuted];
  return (
    <Pressable onPress={() => setOpen(!open)} style={styles.card} accessibilityRole="button" accessibilityState={{ expanded: open }}>
      <View style={styles.checksHead}>
        <Ionicons name={failed ? 'close-circle' : pending ? 'time-outline' : 'checkmark-circle'} size={16} color={failed ? colors.destructive : pending ? colors.warning : colors.green} />
        <Text style={styles.checksTitle}>Checks · {summary}</Text>
        <Ionicons name={open ? 'chevron-up' : 'chevron-down'} size={14} color={colors.textMuted} />
      </View>
      {open &&
        checks.map((c, i) => {
          const [name, color] = icon(c);
          return (
            <View key={c.name + i} style={styles.check}>
              <Ionicons name={name as any} size={14} color={color} />
              <Text style={styles.checkName} numberOfLines={1}>{c.name}</Text>
            </View>
          );
        })}
    </Pressable>
  );
}

function FileDiff({ file, styles, colors }: { file: PrFile; styles: Styles; colors: ThemeColors }) {
  const [open, setOpen] = useState(false);
  const lines = useMemo(() => (open ? file.patch.replace(/\n$/, '').split('\n') : []), [open, file.patch]);
  return (
    <View style={styles.file}>
      <Pressable onPress={() => setOpen(!open)} style={styles.fileHead} accessibilityRole="button" accessibilityState={{ expanded: open }}>
        <Ionicons name={open ? 'chevron-down' : 'chevron-forward'} size={14} color={colors.textMuted} />
        <Text style={styles.filePath} numberOfLines={1}>{file.path}</Text>
        <Text style={[styles.count, { color: colors.green }]}>+{file.added}</Text>
        <Text style={[styles.count, { color: colors.destructive }]}>−{file.removed}</Text>
      </Pressable>
      {open && (
        <ScrollView horizontal style={styles.patch}>
          <View>
            {lines.map((line, i) => {
              const tone = line.startsWith('+') ? styles.add : line.startsWith('-') ? styles.del : line.startsWith('@@') ? styles.hunk : null;
              return (
                <Text key={i} style={[styles.code, tone]} selectable>
                  {line || ' '}
                </Text>
              );
            })}
            {file.truncated && <Text style={[styles.code, styles.hunk]}>… cut short; see the rest on the computer</Text>}
          </View>
        </ScrollView>
      )}
    </View>
  );
}

function ActionButton({ label, icon, tone, soft, busy, onPress, styles }: { label: string; icon: string; tone: string; soft: string; busy: boolean; onPress: () => void; styles: Styles }) {
  return (
    <PressableScale onPress={onPress} disabled={busy} style={[styles.action, { backgroundColor: soft }]} accessibilityRole="button">
      {busy ? <ActivityIndicator size="small" color={tone} /> : <Ionicons name={icon as any} size={17} color={tone} />}
      <Text style={[styles.actionText, { color: tone }]}>{label}</Text>
    </PressableScale>
  );
}

const COMPOSE: Record<PrReviewAction, { title: string; placeholder: string; send: string; needsText: boolean }> = {
  approve: { title: 'Approve', placeholder: 'Optional comment', send: 'Approve', needsText: false },
  request_changes: { title: 'Request changes', placeholder: 'What should change?', send: 'Request changes', needsText: true },
  comment: { title: 'Comment', placeholder: 'Your comment', send: 'Comment', needsText: true },
};

function ReviewComposer({ action, onClose, onSend, styles, colors }: { action: PrReviewAction | null; onClose: () => void; onSend: (a: PrReviewAction, body: string) => void; styles: Styles; colors: ThemeColors }) {
  const [body, setBody] = useState('');
  const root = useRef<React.ComponentRef<typeof View>>(null);
  const inset = useKeyboardInset(root);
  const c = action ? COMPOSE[action] : null;
  const ok = !!c && (!c.needsText || !!body.trim());
  return (
    <Modal visible={!!action} transparent animationType="slide" onRequestClose={onClose}>
      <Pressable style={styles.scrim} onPress={onClose} accessibilityLabel="Close" />
      <View ref={root} style={[styles.sheet, { paddingBottom: space.lg + inset }]}>
        <Text style={styles.sheetTitle}>{c?.title}</Text>
        <TextInput
          style={styles.input}
          value={body}
          onChangeText={setBody}
          placeholder={c?.placeholder}
          placeholderTextColor={colors.textMuted}
          multiline
          autoFocus
          accessibilityLabel={c?.placeholder}
        />
        <Pressable
          onPress={() => {
            if (!action || !ok) return;
            onSend(action, body.trim());
            setBody('');
          }}
          disabled={!ok}
          style={[styles.sendBtn, !ok && { opacity: 0.4 }]}
          accessibilityRole="button"
        >
          <Text style={styles.sendText}>{c?.send}</Text>
        </Pressable>
      </View>
    </Modal>
  );
}

type Styles = ReturnType<typeof createStyles>;

const createStyles = (colors: ThemeColors, shape: ThemeShape) => StyleSheet.create({
  root: { flex: 1 },
  list: { padding: space.md, gap: space.sm, flexGrow: 1 },
  empty: { flex: 1, alignItems: 'center', justifyContent: 'center', gap: space.sm, padding: space.xl },
  emptyText: { color: colors.mutedForeground, fontSize: 15, textAlign: 'center', ...font('400') },
  row: { flexDirection: 'row', alignItems: 'center', gap: space.md, padding: space.md, borderRadius: scaledRadius(radius.lg, shape), backgroundColor: colors.card, ...hardShadow(shape) },
  rowBody: { flex: 1, gap: 3 },
  rowTitle: { color: colors.foreground, fontSize: 15, lineHeight: 20, ...font('800') },
  meta: { color: colors.textMuted, fontSize: 12, ...font('600') },
  badges: { flexDirection: 'row', alignItems: 'center', gap: space.sm, flexWrap: 'wrap', marginTop: 2 },
  count: { fontFamily: mono, fontSize: 12 },
  badge: { color: colors.mutedForeground, fontSize: 11, paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999, backgroundColor: colors.raised, overflow: 'hidden', ...font('800') },
  bar: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', paddingHorizontal: space.md, paddingVertical: space.xs },
  back: { flexDirection: 'row', alignItems: 'center', gap: 2, minHeight: 44, paddingRight: space.md },
  backText: { color: colors.accent, fontSize: 16, ...font('700') },
  detail: { padding: space.md, gap: space.md, paddingBottom: space.xl },
  prTitle: { color: colors.foreground, fontSize: 22, lineHeight: 28, ...font('800') },
  result: { flexDirection: 'row', alignItems: 'center', gap: space.sm, padding: space.md, borderRadius: scaledRadius(radius.md, shape), borderWidth: 1.5, backgroundColor: colors.card },
  resultText: { flex: 1, color: colors.foreground, fontSize: 14, ...font('700') },
  card: { padding: space.lg, gap: space.xs, borderRadius: scaledRadius(radius.lg, shape), backgroundColor: colors.card },
  checksHead: { flexDirection: 'row', alignItems: 'center', gap: space.sm, minHeight: 28 },
  checksTitle: { flex: 1, color: colors.foreground, fontSize: 15, ...font('700') },
  check: { flexDirection: 'row', alignItems: 'center', gap: space.sm, paddingLeft: space.lg, minHeight: 28 },
  checkName: { flex: 1, color: colors.mutedForeground, fontSize: 13, ...font('400') },
  section: { color: colors.textMuted, fontSize: 13, marginTop: space.sm, ...font('800') },
  file: { borderRadius: scaledRadius(radius.md, shape), backgroundColor: colors.card, overflow: 'hidden' },
  fileHead: { flexDirection: 'row', alignItems: 'center', gap: space.sm, minHeight: 48, paddingHorizontal: space.md },
  filePath: { flex: 1, color: colors.foreground, fontFamily: mono, fontSize: 12 },
  patch: { backgroundColor: colors.rail },
  code: { fontFamily: mono, fontSize: 11, lineHeight: 16, color: colors.foreground, paddingHorizontal: space.sm },
  add: { backgroundColor: colors.successSoft },
  del: { backgroundColor: colors.dangerSoft },
  hunk: { color: colors.accent },
  actions: { flexDirection: 'row', gap: space.sm, padding: space.md, paddingTop: space.sm, backgroundColor: colors.background },
  action: { flex: 1, flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 6, minHeight: 48, borderRadius: scaledRadius(radius.pill, shape) },
  actionText: { fontSize: 15, ...font('800') },
  scrim: { flex: 1, backgroundColor: colors.scrim },
  sheet: { backgroundColor: colors.card, padding: space.lg, gap: space.md, borderTopLeftRadius: scaledRadius(radius.xl, shape), borderTopRightRadius: scaledRadius(radius.xl, shape) },
  sheetTitle: { color: colors.foreground, fontSize: 18, ...font('800') },
  input: { minHeight: 110, maxHeight: 220, color: colors.foreground, fontSize: 16, padding: space.md, borderRadius: scaledRadius(radius.md, shape), backgroundColor: colors.background, borderWidth: 1.5, borderColor: colors.border, textAlignVertical: 'top', ...font('400') },
  sendBtn: { minHeight: 52, alignItems: 'center', justifyContent: 'center', borderRadius: scaledRadius(radius.pill, shape), backgroundColor: colors.accentFill, ...buttonFrame(colors, shape) },
  sendText: { color: colors.onAccent, fontSize: 16, ...font('800') },
});
