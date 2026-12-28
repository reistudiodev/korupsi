import { Ionicons } from '@expo/vector-icons';
import { CameraView, useCameraPermissions } from 'expo-camera';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Keyboard, KeyboardAvoidingView, Platform, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { lastMac, pair, pairWithCode, parsePairUrl } from '../bridge';
import { Button, IconBubble } from '../components/ui';
import { font, hardShadow, mono, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

type Mode = 'scan' | 'code' | 'link';

const MODES: { id: Mode; label: string; icon: string }[] = [
  { id: 'scan', label: 'Scan QR', icon: 'qr-code-outline' },
  { id: 'code', label: 'Enter code', icon: 'keypad-outline' },
  { id: 'link', label: 'Paste link', icon: 'link-outline' },
];

export function PairScreen() {
  const [mode, setMode] = useState<Mode>('scan');
  const { colors, shape, isDark } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const scroll = useRef<React.ComponentRef<typeof ScrollView>>(null);
  // Typing a code or link: the fields and Connect stay above the keyboard.
  const typing = mode !== 'scan';

  useEffect(() => {
    if (!typing) return;
    const sub = Keyboard.addListener('keyboardDidShow', () => {
      setTimeout(() => scroll.current?.scrollToEnd({ animated: true }), 50);
    });
    return () => sub.remove();
  }, [typing]);

  return (
    <SafeAreaView style={styles.root}>
      <KeyboardAvoidingView style={styles.flex} behavior={Platform.OS === 'android' ? 'height' : undefined} enabled={Platform.OS === 'android'}>
        <ScrollView
          ref={scroll}
          contentContainerStyle={[styles.content, typing && styles.contentTyping]}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="interactive"
          // iOS moves the content above the keyboard by itself (no padding on top of it).
          automaticallyAdjustKeyboardInsets
        >
          {typing ? (
            <View style={styles.compactHeader}>
              <IconBubble name={mode === 'code' ? 'keypad' : 'link'} size={44} />
              <View style={styles.compactText}>
                <Text style={styles.compactTitle} accessibilityRole="header">{"Let's connect your Mac"}</Text>
                <Text style={styles.help}>{mode === 'code' ? 'From Korupsi → Connect Phone on your Mac.' : 'Copy Pairing Link in Connect Phone on your Mac.'}</Text>
              </View>
            </View>
          ) : (
          <>
          <View style={styles.header}>
            <View style={styles.hero}>
              <IconBubble name="phone-portrait" size={56} />
              <Ionicons name="swap-horizontal" size={22} color={colors.textMuted} accessibilityElementsHidden />
              <IconBubble name="laptop" size={56} />
            </View>
            <Text style={styles.title} accessibilityRole="header">{"Let's connect your Mac"}</Text>
            <Text style={styles.subtitle}>Chat with Claude, review PRs and run commands on your Mac, right from your phone.</Text>
          </View>

          <View style={styles.steps}>
            {[
              <>On your Mac, open <Text style={styles.strong}>Korupsi</Text></>,
              <>Choose <Text style={styles.strong}>Connect Phone</Text> (phone icon in the sidebar)</>,
              <>Scan the QR below, or type the 6‑digit code. Same Wi‑Fi on both.</>,
            ].map((line, i) => (
              <View key={i} style={styles.step}>
                <View style={styles.stepNum}><Text style={styles.stepNumText}>{i + 1}</Text></View>
                <Text style={styles.stepText}>{line}</Text>
              </View>
            ))}
          </View>
          </>
          )}

          <View style={styles.seg} accessibilityRole="tablist">
            {MODES.map((m) => {
              const on = m.id === mode;
              return (
                <Pressable key={m.id} onPress={() => setMode(m.id)} style={[styles.segItem, on && styles.segOn]} accessibilityRole="tab" accessibilityState={{ selected: on }}>
                  <Ionicons name={m.icon as any} size={16} color={on ? colors.accent : colors.mutedForeground} />
                  <Text style={[styles.segText, on && styles.segTextOn]}>{m.label}</Text>
                </Pressable>
              );
            })}
          </View>

          {mode === 'scan' && <Scan styles={styles} />}
          {mode === 'code' && <Code styles={styles} colors={colors} />}
          {mode === 'link' && <Link styles={styles} colors={colors} />}
        </ScrollView>
      </KeyboardAvoidingView>
    </SafeAreaView>
  );
}

function Scan({ styles }: { styles: ReturnType<typeof createStyles> }) {
  const [permission, requestPermission] = useCameraPermissions();
  const [error, setError] = useState('');
  const handled = useRef(false);

  if (!permission) return null;
  if (!permission.granted) {
    return (
      <View style={styles.form}>
        <View style={styles.cameraAsk}>
          <IconBubble name="camera" size={56} />
          <Text style={styles.subtitle}>Korupsi uses the camera only to read the pairing QR. You can also type the code instead.</Text>
        </View>
        <Button label="Allow camera" icon="camera" size="lg" onPress={requestPermission} />
      </View>
    );
  }
  return (
    <View style={styles.cameraWrap}>
      <CameraView
        style={StyleSheet.absoluteFill}
        facing="back"
        barcodeScannerSettings={{ barcodeTypes: ['qr'] }}
        onBarcodeScanned={({ data }) => {
          if (handled.current) return;
          const p = parsePairUrl(data);
          if (!p) return setError('That is not a Korupsi pairing code.');
          handled.current = true;
          pair(p);
        }}
      />
      <View style={styles.frame} pointerEvents="none" />
      {!!error && <Text style={[styles.error, styles.cameraError]}>{error}</Text>}
    </View>
  );
}

function Code({ styles, colors }: { styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const [address, setAddress] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const codeInput = useRef<React.ComponentRef<typeof TextInput>>(null);

  useEffect(() => {
    lastMac().then((m) => m && setAddress((a) => a || m.local || m.host));
  }, []);

  const ready = !!address.trim() && code.length === 6 && !busy;
  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError('');
    try {
      await pairWithCode(address, code);
    } catch (e: any) {
      setError(e?.message ?? String(e));
      setBusy(false);
    }
  };

  return (
    <View style={styles.form}>
      <View style={styles.field}>
        <Text style={styles.label}>Mac address</Text>
        <TextInput
          style={styles.input}
          value={address}
          onChangeText={(t) => (setAddress(t), setError(''))}
          placeholder="192.168.1.20, name.local or wss://relay"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType={Platform.OS === 'ios' ? 'url' : 'default'}
          returnKeyType="next"
          onSubmitEditing={() => codeInput.current?.focus()}
          accessibilityLabel="Mac address"
        />
        <Text style={styles.help}>Shown as “Address” in the Connect Phone window.</Text>
      </View>
      <View style={styles.field}>
        <Text style={styles.label}>Code</Text>
        <TextInput
          ref={codeInput}
          style={[styles.input, styles.codeInput]}
          value={code}
          onChangeText={(t) => (setCode(t.replace(/\D/g, '').slice(0, 6)), setError(''))}
          placeholder="000000"
          placeholderTextColor={colors.textMuted}
          keyboardType="number-pad"
          textContentType="oneTimeCode"
          maxLength={6}
          onSubmitEditing={submit}
          accessibilityLabel="Six-digit code"
        />
        <Text style={styles.help}>The six digits under the QR. A code works once and lasts 10 minutes.</Text>
      </View>
      {!!error && <ErrorLine text={error} styles={styles} colors={colors} />}
      <Button label={busy ? 'Connecting…' : 'Connect'} icon="link" size="lg" onPress={submit} disabled={!ready} busy={busy} />
    </View>
  );
}

function Link({ styles, colors }: { styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  const [link, setLink] = useState('');
  const [error, setError] = useState('');
  const submit = () => {
    const p = parsePairUrl(link);
    if (!p) return setError('That is not a Korupsi pairing link.');
    pair(p);
  };
  return (
    <View style={styles.form}>
      <View style={styles.field}>
        <Text style={styles.label}>Pairing link</Text>
        <TextInput
          style={styles.input}
          value={link}
          onChangeText={(t) => (setLink(t), setError(''))}
          placeholder="korupsi://pair?host=…"
          placeholderTextColor={colors.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          accessibilityLabel="Pairing link"
        />
        <Text style={styles.help}>Use “Copy Pairing Link” in the Connect Phone window, then paste it here.</Text>
      </View>
      {!!error && <ErrorLine text={error} styles={styles} colors={colors} />}
      <Button label="Connect" icon="link" size="lg" onPress={submit} disabled={!link.trim()} />
    </View>
  );
}

function ErrorLine({ text, styles, colors }: { text: string; styles: ReturnType<typeof createStyles>; colors: ThemeColors }) {
  return (
    <View style={styles.errorBox} accessibilityRole="alert">
      <Ionicons name="alert-circle" size={18} color={colors.destructive} />
      <Text style={styles.error}>{text}</Text>
    </View>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  root: { flex: 1, backgroundColor: colors.background },
  flex: { flex: 1 },
  content: { flexGrow: 1, padding: space.xl, gap: space.xl },
  contentTyping: { gap: space.lg, paddingTop: space.lg },
  compactHeader: { flexDirection: 'row', alignItems: 'center', gap: space.md },
  compactText: { flex: 1, gap: 2 },
  compactTitle: { color: colors.foreground, fontSize: 22, lineHeight: 28, ...font('800') },
  header: { gap: space.sm, alignItems: 'center' },
  hero: { flexDirection: 'row', alignItems: 'center', gap: space.md, marginBottom: space.md },
  title: { color: colors.foreground, fontSize: 28, lineHeight: 34, textAlign: 'center', ...font('800') },
  subtitle: { color: colors.mutedForeground, fontSize: 16, lineHeight: 23, textAlign: 'center', ...font('400') },
  strong: { color: colors.foreground, ...font('800') },
  steps: { gap: space.md, padding: space.lg, borderRadius: scaledRadius(radius.lg, shape), backgroundColor: colors.card, ...hardShadow(shape) },
  step: { flexDirection: 'row', alignItems: 'center', gap: space.md },
  stepNum: { width: 30, height: 30, borderRadius: 15, alignItems: 'center', justifyContent: 'center', backgroundColor: colors.accentSoft },
  stepNumText: { color: colors.accent, fontSize: 15, ...font('800') },
  stepText: { flex: 1, color: colors.mutedForeground, fontSize: 15, lineHeight: 21, ...font('400') },
  seg: { flexDirection: 'row', backgroundColor: colors.raised, borderRadius: scaledRadius(radius.pill, shape), padding: 4 },
  segItem: { flex: 1, minHeight: 44, flexDirection: 'row', gap: 6, borderRadius: scaledRadius(radius.pill, shape), alignItems: 'center', justifyContent: 'center' },
  segOn: { backgroundColor: isDark ? colors.borderStrong : colors.card, ...hardShadow(shape) },
  segText: { color: colors.mutedForeground, fontSize: 14, ...font('600') },
  segTextOn: { color: colors.foreground, ...font('800') },
  cameraWrap: { flex: 1, minHeight: 320, borderRadius: scaledRadius(radius.xl, shape), overflow: 'hidden', backgroundColor: colors.card, alignItems: 'center', justifyContent: 'center' },
  cameraAsk: { alignItems: 'center', gap: space.md },
  frame: { width: 220, height: 220, borderWidth: 4, borderColor: colors.accent, borderRadius: scaledRadius(radius.xl, shape) },
  cameraError: { flex: 0, position: 'absolute', bottom: space.lg, backgroundColor: colors.card, paddingHorizontal: space.md, paddingVertical: space.sm, borderRadius: scaledRadius(radius.pill, shape), overflow: 'hidden' },
  form: { gap: space.lg },
  field: { gap: space.xs + 2 },
  label: { color: colors.foreground, fontSize: 15, ...font('800') },
  input: { minHeight: 52, borderWidth: 1.5, borderColor: colors.border, borderRadius: scaledRadius(radius.md, shape), paddingHorizontal: space.lg, color: colors.foreground, fontFamily: mono, fontSize: 15, backgroundColor: colors.card },
  codeInput: { fontSize: 28, letterSpacing: 12, textAlign: 'center', minHeight: 64 },
  help: { color: colors.textMuted, fontSize: 13, lineHeight: 18, ...font('400') },
  errorBox: { flexDirection: 'row', alignItems: 'center', gap: space.sm, padding: space.md, borderRadius: scaledRadius(radius.md, shape), backgroundColor: colors.dangerSoft },
  error: { flex: 1, color: colors.destructive, fontSize: 14, lineHeight: 20, ...font('600') },
});
