# Korupsi Mobile — Design System (friendly redesign, 2026-12-26)

Derived with the `ui-ux-pro-max` skill: palette "AI/Chatbot Platform", typography
"Varela Round / Nunito" (friendly, rounded), style "soft UI" (rounded, soft shadows;
full claymorphism/neumorphism rejected for their accessibility risk).
Tokens live in `src/theme.ts`; shared controls in `src/components/ui.tsx`.

## Principles
- Warm and approachable: greet, suggest, explain what happens next (empty states always say what to do).
- Soft surfaces instead of hairlines: cards on a tinted background, `softShadow()` for lift.
- Colour is never the only signal: icons + words on every status (done/exit, approval, offline).
- The Mac's synced theme still wins for colours (`applyHostTheme`); soft tints are derived from it.

## Tokens
| Token | Light | Dark |
|---|---|---|
| background | `#FAF7FF` | `#15122A` |
| card | `#FFFFFF` | `#211C3B` |
| raised | `#F1ECFD` | `#2A2449` |
| foreground | `#1E1B4B` | `#F1EEFF` |
| mutedForeground / textMuted | `#4C4775` / `#655F8E` | `#B9B2DC` / `#9790BE` |
| accent (text) / accentFill (buttons) | `#6D28D9` / `#7C3AED` | `#B69CFF` / `#7C3AED` |
| accentSoft · successSoft · warningSoft · dangerSoft | tints behind icons, chips, banners |

All text colours keep ≥ 4.5:1 on background, card and raised.

- **Font:** Nunito — `font('400' | '600' | '700' | '800')`, never `fontWeight` (custom fonts ignore it).
- **Radius:** `sm 12 · md 16 · lg 22 · xl 28 · pill 999`. Buttons, chips, search and tab indicators are pills.
- **Spacing:** 4/8 rhythm — `xs 4 · sm 8 · md 12 · lg 16 · xl 24 · xxl 32`.
- **Touch:** ≥ 44 pt (primary buttons 48–52); `PressableScale` gives press feedback (scale 0.97, 120/180 ms; dims only with Reduce Motion).

## Components (`src/components/ui.tsx`)
- `Button` — primary / secondary / ghost / danger pill, optional icon, `busy`.
- `IconBubble` — icon in a soft round tint (decorative, hidden from screen readers).
- `EmptyState` — bubble + friendly title + one line + optional actions.
- `PressableScale` — Pressable with press feedback; layout props stay on the outer view.

## Patterns
- Header: round menu button (badge when a chat runs/waits), title + status dot, filled round **+** for a new chat.
- Tab bar: card surface with rounded top, active tab = pill tint behind the icon + bold label.
- Chat: user bubbles tinted (`user`), Claude's replies with a small sparkles avatar, tool calls as soft chips, permission cards with a warning-tinted header ("Claude asks") and pill Allow/Deny.
- Segmented controls: `raised` track, selected = `card` (light) / `borderStrong` (dark).

## Avoid
- Hairline-bordered boxes everywhere, uppercase micro-labels, grey-on-grey text.
- Emoji as icons (use Ionicons), colour-only status, controls under 44 pt.
