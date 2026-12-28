import { useMemo } from 'react';
import { StyleSheet, Text, View } from 'react-native';
import { reconnect, unpair, useBridge } from '../bridge';
import { Button, IconBubble } from './ui';
import { font, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

/** Shown under the header while the Mac can't be reached, with what to do. */
export function ConnectionBanner() {
  const { status, pairing, hostname, via } = useBridge();
  const { colors, shape } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape), [colors, shape]);
  if (!pairing || status === 'connected' || status === 'idle') return null;
  const name = hostname || pairing.name;

  const rejected = status === 'rejected';
  const connecting = status === 'connecting';
  const title = rejected ? `${name} doesn't recognize this phone` : connecting ? `Connecting to ${name}…` : `Can't reach ${name}`;
  const detail = rejected
    ? 'Its pairing was reset. Pair again with the QR or code in Korupsi → Connect Phone.'
    : connecting
      ? `Trying ${via}`
      : 'Check that Korupsi is open on the Mac and both are on the same Wi‑Fi. Trying again…';

  return (
    <View style={[styles.root, rejected && styles.rejected]} accessibilityLiveRegion="polite" accessibilityRole="alert">
      <IconBubble name={rejected ? 'alert-circle' : connecting ? 'sync' : 'cloud-offline'} size={36} tone={rejected ? 'danger' : 'warning'} />
      <View style={styles.text}>
        <Text style={styles.title}>{title}</Text>
        <Text style={styles.detail}>{detail}</Text>
        <View style={styles.actions}>
          {!rejected && <Button label="Try again" icon="refresh" onPress={reconnect} disabled={connecting} variant="secondary" />}
          <Button label="Pair again" onPress={unpair} variant={rejected ? 'primary' : 'ghost'} />
        </View>
      </View>
    </View>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape) => StyleSheet.create({
  root: { flexDirection: 'row', gap: space.md, margin: space.md, marginTop: 0, marginBottom: space.xs, padding: space.md, borderRadius: scaledRadius(radius.lg, shape), backgroundColor: colors.warningSoft },
  rejected: { backgroundColor: colors.dangerSoft },
  text: { flex: 1, gap: 2 },
  title: { color: colors.foreground, fontSize: 15, ...font('800') },
  detail: { color: colors.mutedForeground, fontSize: 14, lineHeight: 20, ...font('400') },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: space.sm, marginTop: space.sm },
});
