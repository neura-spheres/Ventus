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
  const recent = new Map();
  let nextProbe = 0, deferred = 0;
  const videos = document.getElementsByTagName('video');
  const audioPlayers = document.getElementsByTagName('audio');
  const resize = new ResizeObserver(resetPosition);
  let movement = null;
  function resetPosition() {
    movement?.disconnect();
    movement = null;
    schedule();
  }
  function unwatch() {
    resize.disconnect();
    movement?.disconnect();
    movement = null;
  }
  const mediaKey = typeof __ventusMediaKey === 'string' ? __ventusMediaKey : '';
  const send = hover => window.ipc?.postMessage(JSON.stringify({cmd:'media_hover', key:mediaKey, hover}));
  // Releasing the native button or pausing in its context menu can clear hover
  // before the click reaches this WebView. Keep a few recent tokens briefly.
  function remember(candidate) {
    if (!candidate) {
      for (const entry of recent.values()) clearTimeout(entry.timer);
      recent.clear();
      return;
    }
    const existing = recent.get(candidate.token);
    if (existing) clearTimeout(existing.timer);
    if (recent.size >= 4 && !existing) {
      const oldest = recent.keys().next().value;
      clearTimeout(recent.get(oldest)?.timer);
      recent.delete(oldest);
    }
    const timer = setTimeout(() => recent.delete(candidate.token), 15000);
    recent.set(candidate.token, {candidate, timer});
  }
  const parentAcross = el => el?.parentElement || (el?.getRootNode?.() instanceof ShadowRoot ? el.getRootNode().host : null);
  const containsAcross = (ancestor, node) => {
    for (let el = node; el; el = parentAcross(el)) if (el === ancestor) return true;
    return false;
  };
  const closestAcross = (el, sel) => {
    for (let cur = el; cur; cur = parentAcross(cur)) {
      const match = cur.closest?.(sel);
      if (match) return match;
    }
    return null;
  };
  function clear() {
    unwatch();
    if (reported || pointer?.button) send(null);
    if (pointer?.button) pointer = null;
    if (current) remember(current);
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
    const selector = 'article,[role="article"]';
    const item = closestAcross(media, selector);
    const local = link => link?.origin === location.origin && !link.username && !link.password;
    if (item) {
      // Quoted posts can have their own timestamps. Prefer the permalink
      // sharing the closest container with this player, ignoring other articles.
      let container = item, best;
      // Some feeds mark the timestamp on the link itself for accessibility
      // and render plain text inside it instead of a <time> element.
      for (const link of item.querySelectorAll('a[href]')) {
        const bookmark = link.relList.contains('bookmark');
        if (!bookmark && !/(?:^|[-_:])(time|timestamp|permalink)$/i.test(link.id) &&
            !link.querySelector('time,[itemprop="datePublished"]')) continue;
        if (!local(link) || link.closest(selector) !== item || !containsAcross(container, link)) continue;
        let parent = link;
        while (parent && !containsAcross(parent, media)) parent = parentAcross(parent);
        if (parent && (!best || parent !== container || bookmark)) {
          best = link;
          container = parent;
        }
      }
      if (best) return best.href;
    }
    const link = closestAcross(media, 'a[href]');
    if (local(link)) return link.href;
    if (item && document.querySelectorAll(selector).length > 1) return;
    return location.href;
  }

  // elementsFromPoint also includes players hidden behind a sticky bar.
  // Follow the foreground element only until it shares a container with the
  // player. Ordinary player controls and the player's own sticky shell are OK.
  function coveringLayer(node, media) {
    let cover;
    for (let el = node; el && !containsAcross(el, media); el = parentAcross(el)) {
      const position = getComputedStyle(el).position;
      if (position === 'fixed' || position === 'sticky' || el.matches(':modal')) {
        cover = el.getBoundingClientRect();
      }
    }
    return cover;
  }

  function visiblePlayer(media, box, foreground, x, y, clips) {
    if (coveringLayer(foreground, media)) return;
    let left = Math.max(0, box.left), right = Math.min(innerWidth, box.right);
    let top = Math.max(0, box.top), bottom = Math.min(innerHeight, box.bottom);
    let clippedTop = top > box.top + 0.5;
    // The chrome WebView isn't clipped by the page's scrolling containers.
    for (let el = parentAcross(media); el && el !== document.body; el = parentAcross(el)) {
      const style = getComputedStyle(el);
      if (style.overflowY === 'visible' && style.overflowX === 'visible') continue;
      clips.push(el);
      const r = el.getBoundingClientRect();
      // Overflow clips at the padding edge, inside borders and scrollbars.
      if (style.overflowY !== 'visible') {
        const scale = r.height / (el.offsetHeight || r.height || 1);
        const start = r.top + el.clientTop * scale;
        if (start > top) { top = start; clippedTop = true; }
        bottom = Math.min(bottom, start + el.clientHeight * scale);
      }
      if (style.overflowX !== 'visible') {
        const scale = r.width / (el.offsetWidth || r.width || 1);
        const start = r.left + el.clientLeft * scale;
        left = Math.max(left, start);
        right = Math.min(right, start + el.clientWidth * scale);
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
      if (!cover) {
        const audio_above = !audio || (!clippedTop && top >= 30 &&
          !coveringLayer(document.elementFromPoint(right - 24, top - 14), media));
        return {bounds:{right, width, top, height, audio, audio_above}, visibleBox:{left, right, top, bottom}};
      }
      if (cover.bottom <= y) { top = Math.max(top, cover.bottom); clippedTop = true; }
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
      const clips = [];
      const visible = visiblePlayer(media, box, stack[0], x, y, clips);
      if (visible) return {media, src, box, visibleBox:visible.visibleBox, clips, bounds:{...visible.bounds, stream:src.stream}};
    }
  }

  // ResizeObserver misses translations. Keep a tight intersection root around
  // the resting player so the browser wakes us on movement without idle polling.
  function watchPosition(media, box, root = box, ratio = 1) {
    movement?.disconnect();
    const margins = [-root.top, root.right - innerWidth, root.bottom - innerHeight, -root.left];
    const observer = movement = new IntersectionObserver(([entry]) => {
      if (movement !== observer) return;
      const r = entry.boundingClientRect;
      if (moved(r, box) || !entry.isIntersecting) {
        schedule();
      } else if (root === box && entry.intersectionRatio > 0 && entry.intersectionRatio < 1) {
        // A cropped player never reaches 100%. Watch its exposed portion.
        watchPosition(media, box, entry.intersectionRect, entry.intersectionRatio);
      }
    }, {rootMargin:margins.map(n => Math.ceil(n) + 'px').join(' '), threshold:[0, ratio]});
    observer.observe(media);
  }

  function moved(a, b) {
    return a.x !== b.x || a.y !== b.y || a.width !== b.width || a.height !== b.height;
  }

  function refresh() {
    frame = 0;
    if (!pointer || document.hidden || document.fullscreenElement || window.__neuraContentFullscreen) return dismiss();
    nextProbe = performance.now() + 80;
    const scale = pointer.dpr / devicePixelRatio;
    const hit = playerAt(pointer.x * scale, pointer.y * scale);
    if (!hit) return clear();
    const {media, src, box, visibleBox, clips, bounds} = hit;
    const page = src.stream ? pageFor(media) : null;
    const same = current?.media === media && current.key === src.key &&
      current.page === page && current.documentUrl === location.href;
    // Never change the download target under a pointer resting on the circle.
    if (pointer.button && !same) return clear();
    const position = JSON.stringify([bounds, devicePixelRatio]);
    const unchanged = same && reported && current.position === position;
    const token = same ? current.token : newToken();
    const previous = current?.box;
    if (!reported || current?.media !== media || clips.length !== current.clips.length ||
        clips.some((el, i) => el !== current.clips[i])) {
      unwatch();
      resize.observe(media);
      for (const el of clips) resize.observe(el);
    }
    if (current && !same) remember(current);
    current = {media, key:src.key, token, position, page, documentUrl:location.href, box, visibleBox, clips, point:pointer};
    if (reported && previous && moved(previous, box)) {
      // Sample once per frame during motion, then re-arm at the settled box.
      resetPosition();
    } else if (!movement) {
      watchPosition(media, box);
    }
    if (unchanged) return;
    reported = true;
    send({...bounds, token});
  }
  function schedule() {
    if (deferred) { clearTimeout(deferred); deferred = 0; }
    if (pointer && !frame) frame = requestAnimationFrame(refresh);
  }
  function point(e) {
    if (!e.isTrusted || e.pointerType === 'touch' || document.fullscreenElement || window.__neuraContentFullscreen) return;
    // Looking up the first match avoids counting every player in a long feed.
    if (!current && !videos[0] && !audioPlayers[0] && !e.target?.shadowRoot) {
      if (pointer) stopTracking();
      return;
    }
    if (pointer?.button) reported = false;
    pointer = {x:e.clientX, y:e.clientY, dpr:devicePixelRatio};
    if (e.type === 'pointermove' && reported && current?.media.isConnected) {
      const b = current.visibleBox;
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
  listen(window, 'resize', resetPosition);
  listen(document, 'fullscreenchange', dismiss);
  for (const name of ['scroll','loadedmetadata','playing','durationchange']) {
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
    unwatch();
    pointer = null;
    if (deferred) clearTimeout(deferred);
    deferred = nextProbe = 0;
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
  }
  function dismiss() {
    stopTracking();
    clear();
    remember(null);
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
    while (!token || assets.has(token) || recent.has(token) || token === current?.token || token === selected?.token);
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
        if (raw) {
          try { const u = new URL(raw, location.href); u.hash = ''; seen.add(u.href); } catch {}
        }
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
    const recentEntry = recent.get(token);
    const candidate = current?.token === token ? current : recentEntry ? recentEntry.candidate : selected;
    if (!candidate || candidate.token !== token || candidate.documentUrl !== location.href) return null;
    const {media, key, page} = candidate;
    const src = source(media);
    if (!src || src.key !== key || (src.stream && pageFor(media) !== page)) return null;
    if (recentEntry) {
      clearTimeout(recentEntry.timer);
      recent.delete(token);
    }
    if (candidate === current) {
      stopTracking();
      current = null;
      reported = false;
    }
    selected = action === 'qualities' ? candidate : null;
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
      if (signal.aborted || candidate.documentUrl !== location.href ||
          source(media)?.key !== key || pageFor(media) !== page) return null;
    }
    if (stream && !fileBlob) {
      const target = manifest ? url.href : page;
      return target ? {stream:target} : {error:'missing_permalink'};
    }
    if (fileBlob && media.controlsList?.contains('nodownload')) return null;
    return direct(url, fileBlob ? media.localName : '', action);
  }
  // The page gets pointerleave when the native overlay takes the pointer.
  // Chrome confirms the handoff. A delayed reply must not replace a real move.
  download.buttonHover = (token, active) => {
    if (signal.aborted || current?.token !== token) return;
    if (active && !pointer) {
      pointer = {...current.point, button:true};
      schedule();
    } else if (!active && pointer?.button) {
      stopTracking();
      reported = false;
    }
  };
  download.dispose = () => {
    controller.abort();
    dismiss();
    selected = null;
    assets.clear();
    delete window.__ventusDownloadMedia;
  };
  Object.defineProperty(window, '__ventusDownloadMedia', {configurable:true, value:download});
})();
