// Browser chrome owns the button and the click. This document only identifies
// the visible player, including players underneath a separate controls layer.
(() => {
  if (window !== top || !/^https?:$/.test(location.protocol) || window.__ventusDownloadMedia) return;
  const controller = new AbortController();
  const {signal} = controller;
  const listen = (target, name, fn, capture = true) =>
    target.addEventListener(name, fn, {capture, passive:true, signal});
  const assets = new Map();
  let selected = null, catalogPage = null;
  const encrypted = new WeakSet();
  let current = null, pointer = null, frame = 0, reported = false;
  let nextProbe = 0, deferred = 0;
  const videos = document.getElementsByTagName('video');
  const audioPlayers = document.getElementsByTagName('audio');
  const resize = new ResizeObserver(schedule);
  const send = hover => window.ipc?.postMessage(JSON.stringify({cmd:'media_hover', hover}));
  function clear() {
    resize.disconnect();
    if (reported) send(null);
    current = null;
    reported = false;
  }

  function source(media) {
    if (!media.isConnected || media.error || media.mediaKeys || encrypted.has(media) ||
        (window.MediaStream && media.srcObject instanceof MediaStream) || media.duration === Infinity) return;
    const raw = media.currentSrc || media.src;
    if (!raw && !media.srcObject) return;
    let url;
    try { url = raw ? new URL(raw, location.href) : null; } catch { return; }
    if (url && (!/^(https?|blob):$/.test(url.protocol) || url.username || url.password)) return;
    const manifest = !!url && /\.(?:m3u8?|mpd|ism)(?:$|\/)/i.test(url.pathname);
    const stream = !url || url.protocol === 'blob:' || manifest;
    // controlsList describes the built-in file control. A MediaSource URL
    // isn't a file. Only a public page link can be used to resolve that stream.
    if (!stream && media.controlsList?.contains('nodownload')) return;
    return {url, stream, manifest, key:raw || media.srcObject};
  }

  function pageFor(media) {
    // In a feed, use the enclosing item's permalink, never the whole feed.
    const item = media.closest('article,[role="article"]');
    const link = item?.querySelector('a[rel~="bookmark"][href]') ||
      item?.querySelector('time')?.closest('a[href]') || media.closest('a[href]');
    if (link && link.origin === location.origin) return link.href;
    if (item && document.querySelectorAll('article,[role="article"]').length > 1) return;
    return location.href;
  }

  // elementsFromPoint also includes players hidden behind a sticky bar.
  // Follow the foreground element only until it shares a container with the
  // player. Ordinary player controls and the player's own sticky shell are OK.
  function coveringLayer(node, media) {
    let cover;
    for (let el = node; el && !el.contains(media); el = el.parentElement) {
      const position = getComputedStyle(el).position;
      if (position === 'fixed' || position === 'sticky' || el.matches(':modal')) {
        cover = el.getBoundingClientRect();
      }
    }
    return cover;
  }

  function visiblePlayer(media, box, foreground, x, y) {
    if (coveringLayer(foreground, media)) return;
    let left = Math.max(0, box.left), right = Math.min(innerWidth, box.right);
    let top = Math.max(0, box.top), bottom = Math.min(innerHeight, box.bottom);
    // The chrome WebView isn't clipped by the page's scrolling containers.
    for (let el = media.parentElement; el && el !== document.body; el = el.parentElement) {
      const style = getComputedStyle(el);
      if (style.overflowY === 'visible' && style.overflowX === 'visible') continue;
      const r = el.getBoundingClientRect();
      if (style.overflowY !== 'visible') {
        top = Math.max(top, r.top);
        bottom = Math.min(bottom, r.bottom);
      }
      if (style.overflowX !== 'visible') {
        left = Math.max(left, r.left);
        right = Math.min(right, r.right);
      }
    }
    const audio = media.localName === 'audio';
    // Stackable headers can cover the corner while the pointer is still on
    // the video. Move the anchor to the first exposed edge, never onto a bar.
    for (let i = 0; i < 4; i++) {
      const width = right - left, height = bottom - top;
      if (width < 48 || height < (audio ? 24 : 44) ||
          x < left || x >= right || y < top || y >= bottom) return;
      const cover = coveringLayer(document.elementFromPoint(right - 24, top + 1), media);
      if (!cover) return {right, width, top, height, audio};
      if (cover.bottom <= y) top = Math.max(top, cover.bottom);
      else if (cover.left > x) right = Math.min(right, cover.left);
      else return;
    }
  }

  function playerAt(x, y) {
    const stack = document.elementsFromPoint(x,y);
    const hits = new Set();
    for (const el of stack) {
      if (el instanceof HTMLMediaElement) hits.add(el);
      if (el.shadowRoot) {
        for (const child of el.shadowRoot.elementsFromPoint(x,y)) {
          if (child instanceof HTMLMediaElement) hits.add(child);
        }
      }
    }
    // pointer-events:none excludes the video itself from hit testing.
    if (!hits.size) {
      // Look through just the container behind the controls, not the whole feed.
      for (let parent = stack[0]; parent && parent !== document.body; parent = parent.parentElement) {
        if (parent.childElementCount > 32) break;
        for (const el of parent.children) {
          if (!(el instanceof HTMLMediaElement)) continue;
          const r = el.getBoundingClientRect();
          if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) hits.add(el);
        }
        if (hits.size) break;
      }
    }
    for (const media of hits) {
      if (media.checkVisibility?.({opacityProperty:true,visibilityProperty:true}) === false) continue;
      const src = source(media);
      if (!src) continue;
      const box = media.getBoundingClientRect();
      const visible = visiblePlayer(media, box, stack[0], x, y);
      if (visible) return {media, src, box, bounds:{...visible, stream:src.stream}};
    }
  }

  function refresh() {
    frame = 0;
    if (!pointer || document.hidden || document.fullscreenElement) return clear();
    nextProbe = performance.now() + 80;
    const hit = playerAt(pointer.x, pointer.y);
    if (!hit) return clear();
    const {media, src, box, bounds} = hit;
    const page = src.stream ? pageFor(media) : null;
    const same = current?.media === media && current.key === src.key && current.page === page;
    const position = JSON.stringify(bounds);
    if (same && reported && current.position === position) return;
    const token = same ? current.token : newToken();
    if (!reported || current?.media !== media) {
      resize.disconnect();
      resize.observe(media);
    }
    current = {media, key:src.key, token, position, page, box};
    reported = true;
    send({...bounds, token});
  }
  function schedule() {
    if (deferred) { clearTimeout(deferred); deferred = 0; }
    if (pointer && !frame) frame = requestAnimationFrame(refresh);
  }
  function point(e) {
    if (!e.isTrusted || e.pointerType === 'touch') return;
    // Looking up the first match avoids counting every player in a long feed.
    if (!current && !videos[0] && !audioPlayers[0] && !e.target?.shadowRoot) {
      if (pointer) stopTracking();
      return;
    }
    pointer = {x:e.clientX, y:e.clientY};
    if (e.type === 'pointermove' && reported && current?.media.isConnected) {
      const b = current.box;
      if (pointer.x >= b.left && pointer.x < b.right && pointer.y >= b.top && pointer.y < b.bottom) return;
    }
    // Crossing into a new element stays immediate. Limit repeated hit tests
    // while moving across the same non-player background and keep the last move.
    if (!current && !frame && e.type === 'pointermove' && !(e.target instanceof HTMLMediaElement)) {
      const delay = nextProbe - performance.now();
      if (delay > 0) {
        if (!deferred) deferred = setTimeout(schedule, delay);
        return;
      }
    }
    schedule();
  }
  listen(document, 'pointerover', point, true);
  listen(document, 'pointermove', point);
  for (const name of ['scroll','resize','loadedmetadata','playing','durationchange','fullscreenchange']) {
    listen(window, name, schedule);
  }
  listen(document, 'encrypted', e => {
    encrypted.add(e.target);
    if (current?.media === e.target) clear();
  }, true);
  listen(document, 'emptied', e => {
    encrypted.delete(e.target);
    if (current?.media === e.target) clear();
  }, true);
  function stopTracking() {
    resize.disconnect();
    pointer = null;
    if (deferred) clearTimeout(deferred);
    deferred = nextProbe = 0;
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
  }
  function dismiss() {
    stopTracking();
    clear();
  }
  listen(window, 'pagehide', () => {
    dismiss();
    assets.clear();
    selected = null;
  });
  // Ventus also sends visibilitychange while waking an already visible WebView.
  listen(document, 'visibilitychange', () => { if (document.hidden) dismiss(); });
  // The clipped button is a sibling HWND. Keep its reference during the handoff.
  listen(document, 'pointerleave', () => {
    stopTracking();
    if (reported) send(null);
    reported = false;
  }, false);

  function newToken() {
    let token;
    do { token = crypto.getRandomValues(new Uint32Array(1))[0]; }
    while (!token || assets.has(token) || token === current?.token || token === selected?.token);
    return token;
  }

  // Snapshot only on request. Keep signed URLs inside the document until selected.
  function catalog() {
    assets.clear();
    catalogPage = location.href;
    const seen = new Set(), result = [];
    function add(raw, kind, mime = '') {
      if (!raw || raw.length > 16384 || result.length >= 100) return;
      let url;
      try { url = new URL(raw, location.href); } catch { return; }
      if (!/^https?:$/.test(url.protocol) || url.username || url.password) return;
      url.hash = '';
      if (seen.has(url.href)) return;
      seen.add(url.href);
      const name = url.pathname.split('/').pop();
      if (/\.(m4s|ts|cmfv|cmfa)$/i.test(name)) return;
      if (/\.(m3u8?|mpd)$/i.test(name) || /mpegurl|dash\+xml/i.test(mime)) kind = 'Stream';
      else if (!kind) {
        if (/\.(mp4|webm|mov|mkv|ogv)$/i.test(name) || /^video\//.test(mime)) kind = 'Video';
        else if (/\.(m4a|mp3|wav|flac|ogg|opus|aac)$/i.test(name) || /^audio\//.test(mime)) kind = 'Audio';
        else if (/\.(png|jpe?g|gif|avif|webp)$/i.test(name)) kind = 'Image';
        else return;
      }
      const token = newToken();
      assets.set(token, {url, kind});
      result.push({token, kind, name:(name || kind).slice(0,160), host:url.host});
    }
    const players = document.querySelectorAll('video,audio');
    for (const el of players) {
      const src = source(el);
      if (!src || el.controlsList?.contains('nodownload')) {
        const raw = el.currentSrc || el.src;
        if (raw) seen.add(raw.split('#')[0]);
      }
    }
    for (const el of players) {
      if (result.length >= 100) break;
      add(el.currentSrc || el.src, el.localName === 'audio' ? 'Audio' : 'Video');
    }
    const requests = performance.getEntriesByType('resource').slice(-512).reverse();
    for (const r of requests) if (r.initiatorType !== 'img') add(r.name, null, r.contentType);
    for (const img of document.images) {
      if (result.length >= 100) break;
      if (img.naturalWidth && img.naturalHeight) add(img.currentSrc,'Image');
    }
    return result;
  }

  function direct(url, blobName, action) {
    if (action !== 'save' && action !== 'idm') return null;
    url.hash = '';
    if (action === 'idm' || url.origin !== location.origin) return url.href;
    const a = document.createElement('a');
    a.href = url.href;
    a.download = blobName;
    a.click();
    return true;
  }
  async function download(token, action) {
    if (signal.aborted) return null;
    if (action === 'list') return catalog();
    if (assets.has(token)) {
      if (catalogPage !== location.href) return null;
      const {url,kind} = assets.get(token);
      return kind === 'Stream' ? {stream:url.href} : direct(url, '', action);
    }
    const candidate = current?.token === token ? current : selected;
    if (!candidate || candidate.token !== token) return null;
    const {media, key, page} = candidate;
    const src = source(media);
    if (!src || src.key !== key || (src.stream && pageFor(media) !== page)) return null;
    stopTracking();
    current = null;
    selected = action === 'qualities' ? candidate : null;
    reported = false;
    const {url, manifest, stream} = src;
    if (stream && action === 'idm') return null;
    let fileBlob = false;
    if (url?.protocol === 'blob:') {
      // Real Blobs are readable as files. A MediaSource object has no readable
      // blob body. Probe only the headers, never buffer a whole video in JS.
      try {
        const response = await fetch(url.href, {signal:AbortSignal.any([signal,AbortSignal.timeout(2500)])});
        fileBlob = response.ok;
        response.body?.cancel();
      } catch {}
      if (signal.aborted || source(media)?.key !== key || pageFor(media) !== page) return null;
    }
    if (stream && !fileBlob) {
      const target = manifest ? url.href : page;
      return target ? {stream:target} : null;
    }
    if (fileBlob && media.controlsList?.contains('nodownload')) return null;
    return direct(url, fileBlob ? media.localName : '', action);
  }
  download.dispose = () => {
    controller.abort();
    dismiss();
    selected = null;
    assets.clear();
    delete window.__ventusDownloadMedia;
  };
  Object.defineProperty(window, '__ventusDownloadMedia', {configurable:true, value:download});
})();
