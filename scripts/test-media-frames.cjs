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
      if (action === 'menu' && this.slow) return;
      const value = action === 'menu' ? this.clicked || null : action === 'list' ? this.rows : (this.clicked || this.rows).some(r => r.token === token) && token;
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
      local.clicked = () => [{token:3}];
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

test('the arrow is for pictures and not for site graphics', () => {
  const code = fs.readFileSync(path.join(__dirname,'../src/ui/media-download.js'),'utf8');
  const body = code.match(/  function isPicture[\s\S]*?\n  }\n/)[0];
  class HTMLImageElement { constructor(currentSrc,[w,h],[offsetWidth,offsetHeight]) { Object.assign(this,{currentSrc,naturalWidth:w,naturalHeight:h,offsetWidth,offsetHeight}); } }
  const document = {images:[]};
  const isPicture = new Function('HTMLImageElement','document',body+'return isPicture')(HTMLImageElement,document);
  const check = (file,natural,shown,times=1,copies=[]) => {
    const url = new URL(file,'https://site.test/');
    const img = new HTMLImageElement(url.href,natural,shown);
    document.images = [...Array(times).fill(img), ...copies.map(size => new HTMLImageElement(url.href,natural,size))];
    return isPicture(img,{url},{width:shown[0],height:shown[1]});
  };
  assert(check('post.jpg',[1080,1350],[468,585]));
  assert(check('product.jpg',[126,218],[126,218]));
  assert(check('wide-pin.jpg',[472,236],[236,118]));
  assert(check('news.jpg',[349,196],[221,124]));
  assert(check('open.jpg',[1200,1200],[600,600],2,[[84,84],[84,84],[0,0],[0,0]]), 'photo with thumbnails and hidden copies');
  assert(check('carousel.jpg',[640,360],[300,169],3));
  assert(!check('king.png',[150,150],[95,95]), 'game piece');
  assert(!check('pawn.png',[150,150],[200,200],8), 'game piece on a large board');
  assert(!check('strip.jpg',[600,900],[84,84]), 'thumbnail');
  assert(!check('large-strip.jpg',[600,900],[150,150]), 'large thumbnail');
  assert(!check('wide-logo.png',[424,66],[424,66]), 'logo');
  assert(!check('art.svg',[800,800],[1400,1400]), 'drawing');
  assert(!check('blur.jpg',[20,30],[318,477]), 'placeholder');
});

test('a right-click is answered by the frame that got it', async () => {
  const h = harness();
  h.call('settings',true,false);
  h.add([]).port.slow = true;
  h.add([]);
  h.add([]).port.clicked = [{token:5,kind:'Video'}];
  assert.equal((await h.call(0,'menu',false))[0].token,3, 'the page itself');
  const started = Date.now();
  assert.equal((await h.call(0,'menu',true))[0].token,5, 'a frame, without waiting for the slow one');
  assert(Date.now()-started < 150);
  assert.equal(await h.call(5,'save'),5, 'the choice goes back to that frame');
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
