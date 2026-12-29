// Exercise the actual document-start bridge with deterministic frame replies.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');

function harness() {
  let scans = 0;
  const frames = [];
  const listeners = {};
  class Port {
    postMessage(msg) {
      if (msg.type !== 'call') return;
      const [token, action] = msg.args;
      const value = action === 'list' ? this.rows : this.rows.some(r => r.token === token) && token;
      queueMicrotask(() => this.onmessage({data:{type:'reply',id:msg.id,value}}));
    }
    close() {}
  }
  const window = {
    location:{protocol:'https:'},
    document:{querySelectorAll() { scans++; return frames; }},
    addEventListener(name, callback) { listeners[name] = callback; },
    removeEventListener() {},
    MessagePort:Port,
    ResizeObserver:class { disconnect() {} },
    setTimeout,clearTimeout,
    install() {
      const local = window.__ventusDownloadMedia = (token, action) => action === 'list' ? [] : null;
      local.dispose = () => {};
      return local;
    },
  };
  window.top = window.window = window;
  vm.createContext(window);
  const parent = vm.runInContext('window',window);
  vm.runInContext(fs.readFileSync(path.join(__dirname,'../src/ui/media-frames.js'),'utf8'),window);
  return {
    scans:() => scans,
    call:(...args) => window.__ventusMediaBridge('__VENTUS_MEDIA_KEY__', ...args),
    add(rows) {
      const source = {parent,closed:false};
      const frame = {contentWindow:source,isConnected:true,hasAttribute:()=>false};
      frames.push(frame);
      const port = new Port();
      port.rows = rows;
      listeners.message({isTrusted:true,source,data:'ventus:media:__VENTUS_FRAME_KEY__',
        ports:[port],stopImmediatePropagation(){}});
      return {source,frame,port};
    },
  };
}

test('disabled detection skips DOM scans even when frames are created', () => {
  const h = harness();
  for (let i=0;i<40;i++) h.add([]);
  assert.equal(h.scans(),0);
});

test('an image-heavy frame cannot evict the first selectable video in another frame', async () => {
  const h = harness();
  h.call('settings',true,false);
  h.add([{token:9,kind:'Video'}]);
  for(let i=0;i<4;i++) h.add(Array.from({length:100},(_,j)=>({token:100+100*i+j,kind:'Image'})));
  const rows = await h.call(0,'list');
  assert.equal(rows[0].token,9);
  assert.equal(await h.call(9,'save'),9);
});

test('replaced frames cannot receive old selections', async () => {
  const h = harness();
  h.call('settings',true,true);
  const old=h.add([{token:35,kind:'Video'}]);
  await h.call(0,'list');
  old.frame.isConnected=false;
  old.source.closed=true;
  h.add([{token:12,kind:'Video'}]);
  assert.equal(await h.call(35,'save'),null);
});
