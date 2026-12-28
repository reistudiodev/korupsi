// Claude's replies as Markdown: headings, lists, quotes, code blocks, tables
// (shown as code), and **bold** / *italic* / `code` / [links] inside lines.
// Plain JS so it ships as an OTA update, no native module.
import { memo, ReactNode, useMemo } from 'react';
import { Linking, ScrollView, StyleSheet, Text, TextStyle, View } from 'react-native';
import { dividerWidth, font, mono, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

type Block =
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'paragraph'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'quote'; text: string }
  | { kind: 'item'; marker: string; depth: number; text: string }
  | { kind: 'rule' };

function parse(source: string): Block[] {
  const blocks: Block[] = [];
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  let para: string[] = [];
  const flush = () => {
    if (para.length) blocks.push({ kind: 'paragraph', text: para.join('\n') });
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = line.match(/^\s*(```|~~~)/);
    if (fence) {
      flush();
      const body: string[] = [];
      while (++i < lines.length && !lines[i].trimStart().startsWith(fence[1])) body.push(lines[i]);
      blocks.push({ kind: 'code', text: body.join('\n') });
      continue;
    }
    // A table reads fine in a monospace box; real columns don't fit a phone.
    if (/^\s*\|.*\|\s*$/.test(line)) {
      flush();
      const rows = [line];
      while (i + 1 < lines.length && /^\s*\|.*\|\s*$/.test(lines[i + 1])) rows.push(lines[++i]);
      blocks.push({ kind: 'code', text: rows.filter((r) => !/^\s*\|[\s:|-]+\|\s*$/.test(r)).join('\n') });
      continue;
    }
    let m;
    if (!line.trim()) flush();
    else if ((m = line.match(/^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/))) {
      flush();
      blocks.push({ kind: 'heading', level: m[1].length, text: m[2] });
    } else if (/^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line)) {
      flush();
      blocks.push({ kind: 'rule' });
    } else if ((m = line.match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/))) {
      flush();
      const marker = /\d/.test(m[2]) ? m[2].replace(')', '.') : '•';
      blocks.push({ kind: 'item', marker, depth: Math.floor(m[1].replace(/\t/g, '  ').length / 2), text: m[3] });
    } else if ((m = line.match(/^\s*>\s?(.*)$/))) {
      flush();
      const last = blocks[blocks.length - 1];
      if (last?.kind === 'quote') last.text += '\n' + m[1];
      else blocks.push({ kind: 'quote', text: m[1] });
    } else if (para.length === 0 && blocks[blocks.length - 1]?.kind === 'item' && /^\s{2,}\S/.test(line)) {
      (blocks[blocks.length - 1] as { text: string }).text += ' ' + line.trim();
    } else para.push(line);
  }
  flush();
  return blocks;
}

const INLINE = /(`+)([\s\S]+?)\1|\*\*([\s\S]+?)\*\*|__([\s\S]+?)__|\*([^*\s][^*]*?)\*|\b_([^_\s][^_]*?)_\b|~~([\s\S]+?)~~|\[([^\]]+)\]\(([^)\s]+)[^)]*\)/g;

const headingSize = [22, 19, 17, 16, 15, 15];

export const Markdown = memo(function Markdown({ text, style }: { text: string; style?: TextStyle }) {
  const { colors, shape } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape), [colors, shape]);
  const blocks = parse(text);

  function inline(src: string, key = 'i'): ReactNode[] {
    const out: ReactNode[] = [];
    let last = 0, n = 0;
    for (const m of src.matchAll(INLINE)) {
      if (m.index! > last) out.push(src.slice(last, m.index));
      const k = `${key}${n++}`;
      if (m[2] !== undefined) out.push(<Text key={k} style={styles.code}>{m[2]}</Text>);
      else if (m[3] !== undefined || m[4] !== undefined) out.push(<Text key={k} style={styles.bold}>{inline(m[3] ?? m[4], k)}</Text>);
      else if (m[5] !== undefined || m[6] !== undefined) out.push(<Text key={k} style={styles.italic}>{inline(m[5] ?? m[6], k)}</Text>);
      else if (m[7] !== undefined) out.push(<Text key={k} style={styles.strike}>{inline(m[7], k)}</Text>);
      else {
        const url = m[9];
        out.push(<Text key={k} style={styles.link} onPress={() => /^https?:/.test(url) && Linking.openURL(url)}>{inline(m[8], k)}</Text>);
      }
      last = m.index! + m[0].length;
    }
    if (last < src.length) out.push(src.slice(last));
    return out;
  }

  return (
    <View style={styles.root}>
      {blocks.map((b, i) => {
        switch (b.kind) {
          case 'heading':
            return <Text key={i} selectable style={[style, styles.heading, { fontSize: headingSize[b.level - 1], lineHeight: headingSize[b.level - 1] + 6 }]}>{inline(b.text)}</Text>;
          case 'paragraph':
            return <Text key={i} selectable style={style}>{inline(b.text)}</Text>;
          case 'item':
            return (
              <View key={i} style={[styles.item, { paddingLeft: b.depth * space.lg }]}>
                <Text style={[style, styles.marker]}>{b.marker}</Text>
                <Text selectable style={[style, styles.itemText]}>{inline(b.text)}</Text>
              </View>
            );
          case 'quote':
            return <View key={i} style={styles.quote}><Text selectable style={[style, styles.quoteText]}>{inline(b.text)}</Text></View>;
          case 'code':
            return (
              <ScrollView key={i} horizontal style={styles.codeBlock} contentContainerStyle={styles.codeContent}>
                <Text selectable style={styles.codeText}>{b.text}</Text>
              </ScrollView>
            );
          case 'rule':
            return <View key={i} style={styles.rule} />;
        }
      })}
    </View>
  );
});

const createStyles = (colors: ThemeColors, shape: ThemeShape) => StyleSheet.create({
  root: { gap: space.sm },
  heading: { marginTop: space.xs, ...font('800') },
  bold: font('700'),
  italic: { fontStyle: 'italic' },
  strike: { textDecorationLine: 'line-through' },
  link: { color: colors.accent, textDecorationLine: 'underline' },
  code: { fontFamily: mono, fontSize: 13, color: colors.accent, backgroundColor: colors.accentSoft },
  item: { flexDirection: 'row', gap: space.sm },
  marker: { color: colors.mutedForeground, minWidth: 14 },
  itemText: { flex: 1 },
  quote: { borderLeftWidth: 3, borderLeftColor: colors.accent, paddingLeft: space.md },
  quoteText: { color: colors.mutedForeground },
  codeBlock: { backgroundColor: colors.rail, borderRadius: scaledRadius(radius.sm, shape) },
  codeContent: { padding: space.md },
  codeText: { fontFamily: mono, fontSize: 12, lineHeight: 18, color: colors.foreground },
  rule: { height: dividerWidth(shape), backgroundColor: colors.border, marginVertical: space.xs },
});
