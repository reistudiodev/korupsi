// Shared pieces of the friendly redesign: a pressable that gives soft press
// feedback, round icon bubbles, pill buttons and empty states. Colours,
// radii and fonts come from the theme, so the Mac's synced theme still applies.
import { Ionicons } from '@expo/vector-icons';
import { ReactNode, useEffect, useMemo, useState } from 'react';
import { AccessibilityInfo, ActivityIndicator, Animated, Pressable, PressableProps, StyleProp, StyleSheet, Text, View, ViewStyle } from 'react-native';
import { buttonFrame, font, motion, radius, scaledRadius, space, ThemeColors, useTheme } from '../theme';

/** Whether the user asked the system for less motion. */
export function useReducedMotion() {
  const [reduced, setReduced] = useState(false);
  useEffect(() => {
    AccessibilityInfo.isReduceMotionEnabled().then(setReduced).catch(() => {});
    const sub = AccessibilityInfo.addEventListener('reduceMotionChanged', setReduced);
    return () => sub.remove();
  }, []);
  return reduced;
}

type PressableScaleProps = Omit<PressableProps, 'style'> & { style?: StyleProp<ViewStyle>; children?: ReactNode };

/** A Pressable that sinks a little while held (just dims with reduced motion). */
export function PressableScale({ style, children, disabled, onPressIn, onPressOut, ...rest }: PressableScaleProps) {
  const reduced = useReducedMotion();
  const [v] = useState(() => new Animated.Value(0));
  const to = (value: number, duration: number) => Animated.timing(v, { toValue: value, duration, useNativeDriver: true }).start();
  const transform = reduced ? [] : [{ scale: v.interpolate({ inputRange: [0, 1], outputRange: [1, motion.pressScale] }) }];
  const opacity = v.interpolate({ inputRange: [0, 1], outputRange: [1, reduced ? 0.6 : 0.88] });
  const flat = StyleSheet.flatten(style) ?? {};
  // Layout (flex, margins) stays on the outer view so the scale doesn't move neighbours.
  const { flex, flexGrow, flexShrink, flexBasis, alignSelf, margin, marginHorizontal, marginVertical, marginTop, marginBottom, marginLeft, marginRight, width, maxWidth, minWidth, position, top, bottom, left, right, ...inner } = flat;
  const outer = { flex, flexGrow, flexShrink, flexBasis, alignSelf, margin, marginHorizontal, marginVertical, marginTop, marginBottom, marginLeft, marginRight, width, maxWidth, minWidth, position, top, bottom, left, right };
  return (
    <Pressable
      {...rest}
      disabled={disabled}
      style={outer}
      onPressIn={(e) => {
        to(1, motion.press);
        onPressIn?.(e);
      }}
      onPressOut={(e) => {
        to(0, motion.release);
        onPressOut?.(e);
      }}
    >
      <Animated.View style={[inner, { transform, opacity }, disabled && { opacity: 0.45 }]}>{children}</Animated.View>
    </Pressable>
  );
}

type Tone = 'accent' | 'success' | 'warning' | 'danger' | 'muted';

function toneColors(colors: ThemeColors, tone: Tone): { fg: string; bg: string } {
  switch (tone) {
    case 'success':
      return { fg: colors.green, bg: colors.successSoft };
    case 'warning':
      return { fg: colors.warning, bg: colors.warningSoft };
    case 'danger':
      return { fg: colors.destructive, bg: colors.dangerSoft };
    case 'muted':
      return { fg: colors.mutedForeground, bg: colors.raised };
    default:
      return { fg: colors.accent, bg: colors.accentSoft };
  }
}

/** An icon in a soft round bubble (decorative: hidden from screen readers). */
export function IconBubble({ name, size = 40, tone = 'accent' }: { name: string; size?: number; tone?: Tone }) {
  const { colors } = useTheme();
  const { fg, bg } = toneColors(colors, tone);
  return (
    <View
      style={{ width: size, height: size, borderRadius: size / 2, backgroundColor: bg, alignItems: 'center', justifyContent: 'center' }}
      accessibilityElementsHidden
      importantForAccessibility="no-hide-descendants"
    >
      <Ionicons name={name as any} size={Math.round(size * 0.5)} color={fg} />
    </View>
  );
}

type ButtonProps = {
  label: string;
  onPress: () => void;
  variant?: 'primary' | 'secondary' | 'ghost' | 'danger';
  icon?: string;
  busy?: boolean;
  disabled?: boolean;
  size?: 'md' | 'lg';
  style?: StyleProp<ViewStyle>;
  accessibilityLabel?: string;
};

/** A pill button; at least 44pt tall. */
export function Button({ label, onPress, variant = 'primary', icon, busy, disabled, size = 'md', style, accessibilityLabel }: ButtonProps) {
  const { colors, shape } = useTheme();
  const s = useMemo(() => {
    const fg = variant === 'primary' ? colors.onAccent : variant === 'danger' ? colors.destructive : variant === 'ghost' ? colors.accent : colors.foreground;
    const bg = variant === 'primary' ? colors.accentFill : variant === 'danger' ? colors.dangerSoft : variant === 'ghost' ? 'transparent' : colors.raised;
    return {
      fg,
      box: {
        minHeight: size === 'lg' ? 52 : 44,
        paddingHorizontal: size === 'lg' ? space.xl : space.lg,
        borderRadius: scaledRadius(radius.pill, shape),
        backgroundColor: bg,
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'center',
        gap: space.sm,
        ...(variant === 'primary' ? buttonFrame(colors, shape) : {}),
      } as ViewStyle,
      text: { color: fg, fontSize: size === 'lg' ? 17 : 15, ...font(shape.buttonWeight) },
    };
  }, [colors, shape, variant, size]);
  return (
    <PressableScale
      onPress={onPress}
      disabled={disabled || busy}
      style={[s.box, style]}
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
      accessibilityState={{ disabled: !!(disabled || busy), busy: !!busy }}
    >
      {busy ? <ActivityIndicator color={s.fg} /> : icon ? <Ionicons name={icon as any} size={18} color={s.fg} /> : null}
      <Text style={s.text} numberOfLines={1}>{label}</Text>
    </PressableScale>
  );
}

/** A centred "nothing here yet" with a friendly line and an optional action. */
export function EmptyState({ icon, title, body, tone, children }: { icon: string; title: string; body?: string; tone?: Tone; children?: ReactNode }) {
  const { colors } = useTheme();
  return (
    <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: space.sm, paddingHorizontal: space.xl, paddingVertical: space.xxl }}>
      <IconBubble name={icon} size={64} tone={tone} />
      <Text style={{ color: colors.foreground, fontSize: 20, lineHeight: 26, textAlign: 'center', marginTop: space.sm, ...font('800') }} accessibilityRole="header">
        {title}
      </Text>
      {!!body && <Text style={{ color: colors.mutedForeground, fontSize: 15, lineHeight: 22, textAlign: 'center', maxWidth: 320, ...font('400') }}>{body}</Text>}
      {children && <View style={{ marginTop: space.md, alignItems: 'stretch', gap: space.sm, alignSelf: 'stretch', maxWidth: 420, width: '100%' }}>{children}</View>}
    </View>
  );
}
