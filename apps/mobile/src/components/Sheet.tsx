import { Ionicons } from '@expo/vector-icons';
import { useMemo } from 'react';
import { Modal, Pressable, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { font, hardShadow, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

export type SheetOption = { id: string; label: string; hint?: string; icon?: string };

/** A bottom sheet of choices; tapping outside closes it. */
export function Sheet(props: {
  visible: boolean;
  title?: string;
  options: SheetOption[];
  selected?: string;
  onSelect: (id: string) => void;
  onClose: () => void;
}) {
  const insets = useSafeAreaInsets();
  const { colors, shape } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape), [colors, shape]);
  return (
    <Modal visible={props.visible} transparent animationType="slide" onRequestClose={props.onClose}>
      <Pressable style={styles.scrim} onPress={props.onClose} accessibilityLabel="Close" accessibilityRole="button" />
      <View style={[styles.sheet, { paddingBottom: Math.max(insets.bottom, space.lg) + space.sm }]}>
        <View style={styles.grabber} />
        {props.title && <Text style={styles.title}>{props.title}</Text>}
        {props.options.map((o) => {
          const on = o.id === props.selected;
          return (
            <Pressable
              key={o.id}
              onPress={() => { props.onClose(); props.onSelect(o.id); }}
              style={({ pressed }) => [styles.option, on && styles.on, pressed && styles.pressed]}
              accessibilityRole="button"
              accessibilityState={{ selected: on }}
            >
              {o.icon && (
                <View style={[styles.icon, on && styles.iconOn]}>
                  <Ionicons name={o.icon as any} size={19} color={on ? colors.onAccent : colors.accent} />
                </View>
              )}
              <View style={styles.text}>
                <Text style={styles.label}>{o.label}</Text>
                {o.hint && <Text style={styles.hint}>{o.hint}</Text>}
              </View>
              {on && <Ionicons name="checkmark" size={20} color={colors.accent} />}
            </Pressable>
          );
        })}
      </View>
    </Modal>
  );
}

const createStyles = (colors: ThemeColors, shape: ThemeShape) => StyleSheet.create({
  scrim: { flex: 1, backgroundColor: colors.scrim },
  sheet: { backgroundColor: colors.card, borderTopLeftRadius: scaledRadius(radius.xl, shape), borderTopRightRadius: scaledRadius(radius.xl, shape), paddingHorizontal: space.md, paddingTop: space.sm, gap: 4 },
  grabber: { alignSelf: 'center', width: 40, height: 5, borderRadius: 3, backgroundColor: colors.borderStrong, marginBottom: space.md },
  title: { color: colors.foreground, fontSize: 17, marginHorizontal: space.sm, marginBottom: space.sm, ...font('800') },
  option: { flexDirection: 'row', alignItems: 'center', gap: space.md, minHeight: 56, paddingHorizontal: space.sm, paddingVertical: space.sm, borderRadius: scaledRadius(radius.md, shape) },
  on: { backgroundColor: colors.accentSoft, ...(shape.borderWidth > 1 ? { borderWidth: shape.borderWidth, borderColor: colors.border, ...hardShadow(shape) } : {}) },
  pressed: { backgroundColor: colors.raised },
  icon: { width: 38, height: 38, borderRadius: 19, alignItems: 'center', justifyContent: 'center', backgroundColor: colors.accentSoft },
  iconOn: { backgroundColor: colors.accentFill },
  text: { flex: 1 },
  label: { color: colors.foreground, fontSize: 16, ...font('700') },
  hint: { color: colors.mutedForeground, fontSize: 13, lineHeight: 18, marginTop: 2, ...font('400') },
});
