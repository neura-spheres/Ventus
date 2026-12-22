const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const settings = source.match(/let _lastNewtabSettingsSig = null;[\s\S]*?(?=\r?\nfunction shortcutIconUrl)/)[0];
const setter = source.match(/  setNewtabWallpaperData\(d\) \{[\s\S]*?(?=\r?\n  setQuickLinkFavicons)/)[0];

test('replacing an uploaded wallpaper with equal-length data refreshes the page', () => {
  const rendered = [];
  const root = {classList: {toggle() {}, add() {}, remove() {}}, style: {removeProperty() {}}};
  const ctx = vm.createContext({
    document: {getElementById: () => root},
    window: {},
    newtabSettings: () => ({wallpaper_source: 'upload'}),
    clockStyle: () => 'sf',
    customNewtabFontColor: () => '',
    effectiveTheme: () => 'dark',
    applyAppsWallpaper() {},
    refreshChromeBlurIfIdle() {},
    syncNewtabSettingsUI() {},
    rendered,
  });
  vm.runInContext(`
    let newtabWallpaperData = '';
    function initWallpaper() { rendered.push(newtabWallpaperData); }
    ${settings}
    window.__neura = { ${setter} };
    window.__neura.setNewtabWallpaperData('data:image/png;base64,AAAA');
    window.__neura.setNewtabWallpaperData('data:image/png;base64,BBBB');
    applyNewtabSettings();
  `, ctx);
  assert.deepEqual(rendered, ['data:image/png;base64,AAAA', 'data:image/png;base64,BBBB']);
});
