const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const html = fs.readFileSync(path.join(__dirname, '../src/ui/chrome.html'), 'utf8');
const cut = (from, to) => html.slice(html.indexOf(from), html.indexOf(to));
const resolveOverlayEdge = new Function(
  cut('const _RE_CSS_RGBA', 'function _cancelOverlayAnim') +
  cut('function parseCssRgba', '// The popup\'s edge paint') +
  cut('function resolveOverlayEdge', 'function computeOverlayCornerAlpha') +
  'return resolveOverlayEdge;'
)();

// What CSS paints for a border pixel: the page, dimmed, under the background, under the border.
const over = (top, a, under) => top * a + under * (1 - a);
const cases = [
  ['light glass', 'rgba(0, 0, 0, 0.1)', 0, 0.1, 'rgba(249, 249, 249, 0.78)', 249, 0.78, 1],
  ['dark glass', 'rgba(255, 255, 255, 0.12)', 255, 0.12, 'rgba(30, 30, 30, 0.72)', 30, 0.72, 0.55],
  ['opaque', 'rgb(46, 46, 46)', 46, 1, 'rgb(20, 20, 20)', 20, 1, 1],
];
for (const [name, borderCss, border, ba, bgCss, bg, bga, dim] of cases) {
  test(`${name} popup corner matches its border over any page`, () => {
    const edge = resolveOverlayEdge({
      borderBottomWidth: '1px', borderBottomColor: borderCss, backgroundColor: bgCss,
      backdropFilter: dim < 1 ? `blur(28px) saturate(1.7) brightness(${dim})` : 'none',
    });
    for (const page of [0, 128, 255]) {
      const want = over(border, ba, over(bg, bga, page * dim));
      assert.ok(Math.abs(over(edge.rgb & 255, edge.alpha, page) - want) < 1, `${name} on ${page}`);
    }
  });
}

test('popups without a border get no painted edge', () => {
  assert.equal(resolveOverlayEdge({ borderBottomWidth: '0px' }), null);
});

test('the first popup opened for an owner keeps updating its corners after the animation', () => {
  const stillVisible = new Function(
    'const _chromeOverlaySeq = {}; const getComputedStyle = () => ({ display: "block", visibility: "visible" });' +
    cut('function _overlayStillVisible', 'function resetChromeOverlayCache') +
    'return _overlayStillVisible;'
  )();
  assert.equal(stillVisible('history', { isConnected: true, offsetWidth: 360 }, 0), true);
});
