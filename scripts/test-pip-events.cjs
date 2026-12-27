// Run with node. Drive the injected hooks without a camera or native PiP window.
const assert = require('node:assert/strict');
const src = require('node:fs').readFileSync(__dirname + '/../src/runtime/scripts.rs', 'utf8').replaceAll('\r', '');
function section(start, end) {
  const a = src.indexOf(start), b = src.indexOf(end, a);
  assert(a >= 0 && b > a);
  return src.slice(a, b);
}
const listeners = {};
const document = {
  hidden: true, querySelectorAll: () => [],
  addEventListener(name, fn) { (listeners[name] ??= []).push(fn); },
  exitPictureInPicture() {
    this.pictureInPictureElement = null;
    emit('leavepictureinpicture');
    return Promise.resolve();
  }
};
function emit(type) {
  for (const fn of listeners[type] || []) fn({target: video, isTrusted: true});
}
let finish;
class Video {
  requestPictureInPicture() {
    return new Promise(resolve => {
      finish = () => {
        document.pictureInPictureElement = this;
        emit('enterpictureinpicture');
        resolve({});
      };
    });
  }
}
const video = new Video();
const pip = {closed: false, addEventListener(){}, performance, requestAnimationFrame: fn => { pip.paint = fn; }};
const dpip = {async requestWindow() { return this.window = pip; }};
const w = {
  HTMLVideoElement: Video, documentPictureInPicture: dpip, addEventListener(){},
  requestAnimationFrame: () => 1, cancelAnimationFrame(){}
};
const nav = {mediaSession: {playbackState: 'playing'}};
const posts = [];
const inject = section('const wrapNative =', '// All tabs')
  + section('const __mediaActions =', "  (() => {\n    if (location.origin")
  + "const __collectMedia = () => []; __mediaActions.set('enterpictureinpicture', handler);"
  + section('window.__neuraCanAutoPip =', 'const __checkAudio');
new Function('window', 'document', 'navigator', 'post', '__PIP_KEY__', 'handler', inject)(
  w, document, nav, m => posts.push(m), 'test', () => { void video.requestPictureInPicture(); });

(async () => {
  assert.equal(w.__neuraAutoPipEnter(), true);
  document.hidden = false;
  w.__neuraAutoPipExit();
  finish();
  await Promise.resolve();
  assert(!document.pictureInPictureElement, 'late video PiP survived the tab return');
  assert.deepEqual(posts.filter(m => m.cmd === 'pip_video').map(m => m.active), [true, false]);
  video.requestPictureInPicture();
  finish();
  w.__neuraAutoPipExit();
  assert.equal(document.pictureInPictureElement, video, 'manual video PiP was closed');
  await document.exitPictureInPicture();
  await dpip.requestWindow();
  let count = 0;
  w.requestAnimationFrame(() => count++);
  document.hidden = true;
  emit('visibilitychange');
  pip.paint(0);
  assert.equal(count, 1);
  console.log('Late entry, manual video and queued PiP frames passed');
})();
