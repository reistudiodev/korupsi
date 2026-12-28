/** The Home Screen widget agents fill in and the turn Live Activity. */
/** @type {import('@bacons/apple-targets/app.plugin').ConfigFunction} */
module.exports = (config) => ({
  type: 'widget',
  name: 'KorupsiWidget',
  displayName: 'Korupsi',
  icon: '../../assets/icon.png',
  deploymentTarget: '16.4',
  frameworks: ['SwiftUI', 'WidgetKit', 'ActivityKit'],
  colors: {
    $accent: { color: '#7C3AED', darkColor: '#C084FC' },
    $widgetBackground: { color: '#FFFFFF', darkColor: '#0F0E17' },
    // The same, by a name SwiftUI can use (Color("surface")).
    surface: { color: '#FFFFFF', darkColor: '#0F0E17' },
  },
  entitlements: {
    'com.apple.security.application-groups': config.ios.entitlements['com.apple.security.application-groups'],
  },
});
