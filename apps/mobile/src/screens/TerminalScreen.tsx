import { Ionicons } from '@expo/vector-icons';
import { useMemo, useRef, useState } from 'react';
import { FlatList, Pressable, StyleSheet, Text, TextInput, View } from 'react-native';
import { clearRuns, killCommand, runCommand, useBridge } from '../bridge';
import { EmptyState, PressableScale } from '../components/ui';
import { useKeyboardInset } from '../components/useKeyboardInset';
import { font, mono, radius, scaledRadius, softShadow, space, ThemeColors, ThemeShape, useTheme } from '../theme';

export function TerminalScreen() {
  const { runs, status } = useBridge();
  const { colors, shape, isDark } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const [command, setCommand] = useState('');
  const root = useRef<React.ComponentRef<typeof View>>(null);
  const inset = useKeyboardInset(root);
  // Newest first, inverted: output stays pinned to the bottom.
  const items = useMemo(() => [...runs].reverse(), [runs]);
  const canRun = !!command.trim() && status === 'connected';

  const submit = () => {
    if (!canRun) return;
    runCommand(command.trim());
    setCommand('');
  };

  return (
    <View ref={root} style={[styles.root, { paddingBottom: inset }]}>
      {runs.length === 0 ? (
        <EmptyState icon="terminal" title="Run a command" body="Commands run in the working folder on your Mac, and their output streams here." />
      ) : (
        <FlatList
          inverted
          data={items}
          keyExtractor={(r) => r.id}
          style={styles.term}
          contentContainerStyle={styles.list}
          keyboardDismissMode="interactive"
          keyboardShouldPersistTaps="handled"
          renderItem={({ item }) => (
            <View style={styles.run}>
              <View style={styles.runHead}>
                <Text style={styles.prompt}>$</Text>
                <Text style={styles.command} selectable>{item.command}</Text>
                {item.running ? (
                  <Pressable onPress={() => killCommand(item.id)} hitSlop={12} accessibilityLabel="Stop command" accessibilityRole="button">
                    <Ionicons name="stop-circle-outline" size={20} color={colors.destructive} />
                  </Pressable>
                ) : (
                  <Text style={[styles.exit, item.exitCode ? styles.exitBad : styles.exitOk]}>
                    {item.exitCode === 0 ? 'done' : `exit ${item.exitCode ?? '–'}`}
                  </Text>
                )}
              </View>
              {!!item.output && <Text style={styles.output} selectable>{item.output}</Text>}
            </View>
          )}
        />
      )}
      <View style={styles.bar}>
        <Text style={styles.dollar}>$</Text>
        <TextInput
          style={styles.input}
          value={command}
          onChangeText={setCommand}
          onSubmitEditing={submit}
          placeholder="Run a command"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          returnKeyType="send"
          accessibilityLabel="Shell command"
        />
        {runs.some((r) => !r.running) && !command && (
          <Pressable onPress={clearRuns} style={styles.round} accessibilityLabel="Clear finished commands" accessibilityRole="button">
            <Ionicons name="trash-outline" size={18} color={colors.mutedForeground} />
          </Pressable>
        )}
        <PressableScale onPress={submit} disabled={!canRun} style={[styles.send, !canRun && styles.sendOff]} accessibilityLabel="Run command" accessibilityRole="button">
          <Ionicons name="play" size={18} color={canRun ? colors.onAccent : colors.textMuted} />
        </PressableScale>
      </View>
    </View>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  root: { flex: 1, backgroundColor: colors.background },
  term: { margin: space.md, marginBottom: 0, backgroundColor: colors.rail, borderRadius: scaledRadius(radius.lg, shape) },
  list: { padding: space.lg, gap: space.lg },
  run: { gap: space.xs },
  runHead: { flexDirection: 'row', alignItems: 'center', gap: space.sm },
  prompt: { color: colors.accent, fontFamily: mono, fontSize: 13 },
  command: { flex: 1, color: colors.foreground, fontFamily: mono, fontSize: 13 },
  exit: { fontSize: 11, paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999, overflow: 'hidden', ...font('800') },
  exitOk: { color: colors.green, backgroundColor: colors.successSoft },
  exitBad: { color: colors.destructive, backgroundColor: colors.dangerSoft },
  output: { color: colors.mutedForeground, fontFamily: mono, fontSize: 12, lineHeight: 18 },
  bar: { flexDirection: 'row', alignItems: 'center', gap: space.sm, margin: space.md, paddingLeft: space.lg, paddingRight: space.xs + 2, minHeight: 56, backgroundColor: colors.card, borderRadius: scaledRadius(radius.pill, shape), ...softShadow(shape, isDark, 2) },
  dollar: { color: colors.accent, fontFamily: mono, fontSize: 15 },
  input: { flex: 1, minHeight: 44, color: colors.foreground, fontFamily: mono, fontSize: 14 },
  round: { width: 44, height: 44, borderRadius: 22, alignItems: 'center', justifyContent: 'center' },
  send: { width: 44, height: 44, borderRadius: 22, backgroundColor: colors.accentFill, alignItems: 'center', justifyContent: 'center' },
  sendOff: { backgroundColor: colors.raised },
});
