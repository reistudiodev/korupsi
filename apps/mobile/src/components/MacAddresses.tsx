import { Ionicons } from '@expo/vector-icons';
import * as Clipboard from 'expo-clipboard';
import { useMemo, useState } from 'react';
import { Platform, Pressable, StyleSheet, Text, View } from 'react-native';
import { useBridge } from '../bridge';
import { dividerWidth, font, hardShadow, mono, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

/**
 * The Mac's two addresses on this network: its `.local` name (stays the
 * same) and its IP (can change). Add a server's port to open it.
 */
export function MacAddresses() {
  const { pairing, via } = useBridge();
  const { colors, shape } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape), [colors, shape]);
  const [copied, setCopied] = useState<string | null>(null);
  if (!pairing) return null;

  const rows = [
    pairing.local && {
      label: 'Name',
      host: pairing.local,
      hint: Platform.OS === 'android' ? "Stays the same. Some Android browsers can't open .local names." : 'Stays the same when the IP changes.',
    },
    { label: 'IP', host: pairing.host, hint: 'Can change when the Mac reconnects to Wi‑Fi.' },
  ].filter(Boolean) as { label: string; host: string; hint: string }[];

  const copy = async (url: string) => {
    await Clipboard.setStringAsync(url);
    setCopied(url);
    setTimeout(() => setCopied((c) => (c === url ? null : c)), 1500);
  };

  return (
    <View style={styles.card}>
      <Text style={styles.title}>Your Mac on this network</Text>
      {rows.map((r) => {
        const url = r.host;
        return (
          <View key={r.label} style={styles.row}>
            <View style={styles.text}>
              <View style={styles.labelRow}>
                <Text style={styles.label}>{r.label}</Text>
                {via === r.host && <Text style={styles.badge}>connected</Text>}
              </View>
              <Text style={styles.url} selectable numberOfLines={1} ellipsizeMode="middle">{url}</Text>
              <Text style={styles.hint}>{r.hint}</Text>
            </View>
            <Pressable onPress={() => copy(url)} style={styles.icon} accessibilityLabel={`Copy ${url}`} accessibilityRole="button">
              <Ionicons name={copied === url ? 'checkmark' : 'copy-outline'} size={18} color={copied === url ? colors.green : colors.accent} />
            </Pressable>
          </View>
        );
      })}
      <Text style={styles.foot}>
        To open a server running on your Mac, add its port: <Text style={styles.code}>{rows[0].host}:3000</Text>
      </Text>
    </View>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape) => StyleSheet.create({
  card: { backgroundColor: colors.card, borderRadius: scaledRadius(radius.lg, shape), padding: space.lg, gap: space.sm, ...hardShadow(shape) },
  title: { color: colors.foreground, fontSize: 15, ...font('800') },
  row: { flexDirection: 'row', alignItems: 'center', gap: space.xs, paddingTop: space.sm, borderTopWidth: dividerWidth(shape), borderTopColor: colors.border },
  text: { flex: 1, minWidth: 0 },
  labelRow: { flexDirection: 'row', alignItems: 'center', gap: space.sm },
  label: { color: colors.textMuted, fontSize: 12, ...font('700') },
  badge: { color: colors.green, fontSize: 11, paddingHorizontal: 8, paddingVertical: 1, borderRadius: 999, backgroundColor: colors.successSoft, overflow: 'hidden', ...font('700') },
  url: { color: colors.foreground, fontFamily: mono, fontSize: 13, marginTop: 2 },
  hint: { color: colors.textMuted, fontSize: 12, marginTop: 2, ...font('400') },
  icon: { width: 44, height: 44, alignItems: 'center', justifyContent: 'center', borderRadius: 22, backgroundColor: colors.accentSoft },
  foot: { color: colors.textMuted, fontSize: 12, lineHeight: 17, ...font('400') },
  code: { fontFamily: mono, color: colors.mutedForeground },
});
