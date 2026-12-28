// Adds the "Ask Korupsi" App Intent (native/AskKorupsiIntent.swift) to the
// app target, where Siri and Shortcuts find App Shortcuts.
const fs = require('fs');
const path = require('path');
const { IOSConfig, withDangerousMod, withXcodeProject } = require('expo/config-plugins');

const FILE = 'AskKorupsiIntent.swift';

module.exports = function withAskIntent(config) {
  config = withXcodeProject(config, (c) => {
    const name = IOSConfig.XcodeUtils.getProjectName(c.modRequest.projectRoot);
    const filepath = `${name}/${FILE}`;
    if (!c.modResults.hasFile(filepath)) {
      IOSConfig.XcodeUtils.addBuildSourceFileToGroup({ filepath, groupName: name, project: c.modResults });
    }
    return c;
  });
  return withDangerousMod(config, [
    'ios',
    (c) => {
      const name = IOSConfig.XcodeUtils.getProjectName(c.modRequest.projectRoot);
      fs.copyFileSync(path.join(c.modRequest.projectRoot, 'native', FILE), path.join(c.modRequest.platformProjectRoot, name, FILE));
      return c;
    },
  ]);
};
