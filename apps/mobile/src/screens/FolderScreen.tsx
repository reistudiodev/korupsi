import { Ionicons } from '@expo/vector-icons';
import { useEffect, useMemo, useState } from 'react';
import { FlatList, Pressable, ScrollView, StyleSheet, Text, View } from 'react-native';
import { listDir, listProjects, setCwd, unpair, useBridge } from '../bridge';
import { MacAddresses } from '../components/MacAddresses';
import { Button } from '../components/ui';
import { dividerWidth, font, hardShadow, mono, radius, scaledRadius, space, ThemeColors, ThemeShape, useTheme } from '../theme';

export function FolderScreen() {
  const { dir, cwd, status, projects, busy } = useBridge();
  const { colors, shape, isDark } = useTheme();
  const styles = useMemo(() => createStyles(colors, shape, isDark), [colors, shape, isDark]);
  const [view, setView] = useState<'recent' | 'browse'>('recent');

  useEffect(() => {
    if (status === 'connected' && !dir) listDir(cwd);
  }, [status, dir, cwd]);

  useEffect(() => {
    if (status === 'connected') listProjects();
  }, [status, cwd]);

  const here = dir?.path ?? cwd;
  const recent = projects.filter((p) => p.path !== cwd);
  const parts = here.split('/').filter(Boolean);

  const use = (path: string) => {
    setCwd(path);
    listDir(path);
  };

  return (
    <View style={styles.root}>
      <View style={styles.card}>
        <Text style={styles.label}>Working in</Text>
        <Text style={styles.path} selectable numberOfLines={2}>{cwd}</Text>
      </View>

      <MacAddresses />

      <View style={styles.seg} accessibilityRole="tablist">
        {(['recent', 'browse'] as const).map((v) => (
          <Pressable key={v} onPress={() => setView(v)} style={[styles.segItem, view === v && styles.segOn]} accessibilityRole="tab" accessibilityState={{ selected: view === v }}>
            <Text style={[styles.segText, view === v && styles.segTextOn]}>{v === 'recent' ? 'Recent' : 'Browse'}</Text>
          </Pressable>
        ))}
      </View>

      {busy && <Text style={styles.hint}>{"Switching folders stops Claude's current turn."}</Text>}

      {view === 'recent' ? (
        <FlatList
          data={recent}
          keyExtractor={(p) => p.path}
          style={styles.listCard}
          ItemSeparatorComponent={Separator}
          ListEmptyComponent={<Text style={styles.empty}>Folders you use Claude in on your Mac show up here.</Text>}
          renderItem={({ item }) => (
            <Pressable onPress={() => use(item.path)} style={({ pressed }) => [styles.row, pressed && styles.pressed]} accessibilityRole="button" accessibilityLabel={`Use ${item.path}`}>
              <View style={styles.rowIcon}><Ionicons name="folder" size={18} color={colors.accent} /></View>
              <View style={styles.rowText}>
                <Text style={styles.name} numberOfLines={1}>{item.path.split('/').pop() || item.path}</Text>
                <Text style={styles.sub} numberOfLines={1} ellipsizeMode="head">{item.path}</Text>
              </View>
              <Ionicons name="chevron-forward" size={16} color={colors.textMuted} />
            </Pressable>
          )}
        />
      ) : (
        <>
          <View style={styles.browseHead}>
            <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerStyle={styles.crumbs}>
              <Pressable onPress={() => listDir('/')} hitSlop={8} accessibilityRole="button" accessibilityLabel="Root folder">
                <Text style={styles.crumb}>/</Text>
              </Pressable>
              {parts.map((p, i) => {
                const last = i === parts.length - 1;
                return (
                  <View key={i} style={styles.crumbRow}>
                    <Pressable onPress={() => listDir('/' + parts.slice(0, i + 1).join('/'))} disabled={last} hitSlop={8} accessibilityRole="button">
                      <Text style={[styles.crumb, last && styles.crumbLast]}>{p}</Text>
                    </Pressable>
                    {!last && <Text style={styles.crumbSep}>/</Text>}
                  </View>
                );
              })}
            </ScrollView>
            <Button label={here === cwd ? 'In use' : 'Use'} icon={here === cwd ? 'checkmark' : undefined} onPress={() => setCwd(here)} disabled={here === cwd} />
          </View>
          <FlatList
            data={dir?.entries ?? []}
            keyExtractor={(e) => e.name}
            style={styles.listCard}
            ItemSeparatorComponent={Separator}
            renderItem={({ item }) => (
              <Pressable
                onPress={() => item.dir && listDir(`${here === '/' ? '' : here}/${item.name}`)}
                disabled={!item.dir}
                style={({ pressed }) => [styles.row, pressed && styles.pressed]}
                accessibilityRole={item.dir ? 'button' : 'text'}
              >
                <Ionicons name={item.dir ? 'folder' : 'document-outline'} size={18} color={item.dir ? colors.accent : colors.textMuted} />
                <Text style={[styles.name, styles.rowText, !item.dir && { color: colors.mutedForeground }]} numberOfLines={1}>{item.name}</Text>
                {item.dir && <Ionicons name="chevron-forward" size={16} color={colors.textMuted} />}
              </Pressable>
            )}
            ListFooterComponent={
              <Pressable onPress={unpair} style={styles.unpair} accessibilityRole="button">
                <Ionicons name="log-out-outline" size={18} color={colors.destructive} />
                <Text style={styles.unpairText}>Disconnect this Mac</Text>
              </Pressable>
            }
          />
        </>
      )}
    </View>
  );
}

function Separator() {
  const { colors, shape } = useTheme();
  return <View style={{ height: dividerWidth(shape), backgroundColor: colors.border, marginLeft: shape.borderWidth > 1 ? 0 : 44 }} />;
}

const createStyles = (colors: ThemeColors, shape: ThemeShape, isDark: boolean) => StyleSheet.create({
  root: { flex: 1, backgroundColor: colors.background, padding: space.lg, gap: space.md },
  card: { backgroundColor: colors.accentSoft, borderRadius: scaledRadius(radius.lg, shape), padding: space.lg, gap: 2 },
  label: { color: colors.accent, fontSize: 13, ...font('800') },
  path: { color: colors.foreground, fontFamily: mono, fontSize: 13 },
  seg: { flexDirection: 'row', backgroundColor: colors.raised, borderRadius: scaledRadius(radius.pill, shape), padding: 4 },
  segItem: { flex: 1, minHeight: 40, borderRadius: scaledRadius(radius.pill, shape), alignItems: 'center', justifyContent: 'center' },
  segOn: { backgroundColor: isDark ? colors.borderStrong : colors.card, ...hardShadow(shape) },
  segText: { color: colors.mutedForeground, fontSize: 14, ...font('600') },
  segTextOn: { color: colors.foreground, ...font('800') },
  hint: { color: colors.warning, fontSize: 13, ...font('600') },
  listCard: { flexGrow: 0, backgroundColor: colors.card, borderRadius: scaledRadius(radius.lg, shape), overflow: 'hidden', ...hardShadow(shape) },
  row: { flexDirection: 'row', alignItems: 'center', gap: space.md, minHeight: 56, paddingHorizontal: space.md },
  rowIcon: { width: 34, height: 34, borderRadius: 17, alignItems: 'center', justifyContent: 'center', backgroundColor: colors.accentSoft },
  rowText: { flex: 1 },
  pressed: { backgroundColor: colors.raised },
  name: { color: colors.foreground, fontSize: 15, ...font('700') },
  sub: { color: colors.textMuted, fontFamily: mono, fontSize: 11 },
  empty: { color: colors.mutedForeground, fontSize: 14, textAlign: 'center', padding: space.xl, ...font('400') },
  browseHead: { flexDirection: 'row', alignItems: 'center', gap: space.sm },
  crumbs: { alignItems: 'center', paddingRight: space.sm },
  crumbRow: { flexDirection: 'row', alignItems: 'center' },
  crumb: { color: colors.mutedForeground, fontFamily: mono, fontSize: 13, paddingVertical: space.sm },
  crumbLast: { color: colors.foreground },
  crumbSep: { color: colors.textMuted, fontFamily: mono, fontSize: 13, marginHorizontal: 4 },
  disabled: { opacity: 0.45 },
  unpair: { flexDirection: 'row', gap: space.sm, alignItems: 'center', justifyContent: 'center', minHeight: 56, borderTopWidth: dividerWidth(shape), borderTopColor: colors.border },
  unpairText: { color: colors.destructive, fontSize: 15, ...font('700') },
});
