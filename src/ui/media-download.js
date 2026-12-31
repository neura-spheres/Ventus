// Browser chrome owns the button and the click. This document only identifies
// the visible player, including players underneath a separate controls layer.
function install(report, showButton) {
  const controller = new AbortController();
  const {signal} = controller;
  const listen = (target, name, fn, capture = true) =>
    target.addEventListener(name, fn, {capture, passive:true, signal});
  const assets = new Map();
  let selected = null, click = null, picked = [], catalogPage = null;
  const encrypted = new WeakSet();
  let current = null, pointer = null, frame = 0, reported = false;
  const recent = new Map();
  let nextProbe = 0, deferred = 0;
  const videos = document.getElementsByTagName('video');
  const audioPlayers = document.getElementsByTagName('audio');
  const resize = new ResizeObserver(resetPosition);
  const clipChanges = new MutationObserver(resetPosition);
  let movement = null;
  function resetPosition() {
    movement?.disconnect();
    movement = null;
    schedule();
  }
  function unwatch() {
    resize.disconnect();
    clipChanges.disconnect();
    movement?.disconnect();
    movement = null;
  }
  const send = report;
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
    const image = !(media instanceof HTMLMediaElement);
    let raw;
    if (media instanceof HTMLImageElement) {
      if (!media.complete || !media.naturalWidth || !media.naturalHeight) return;
      raw = media.currentSrc || media.src;
    } else if (image) {
      raw = getComputedStyle(media).backgroundImage.match(/^url\("([^"]+)"\)$/)?.[1];
      if (!raw) return;
    } else raw = media.currentSrc || media.src;
    if (!raw && !media.srcObject) return;
    if (image && /^data:image\/(png|jpeg|gif|webp|avif|bmp|x-icon)(?:;|,)/i.test(raw)) {
      return {image, inline:true, stream:false, key:raw};
    }
    let url;
    try { url = raw ? new URL(raw, location.href) : null; } catch { return; }
    if (url && (!/^(https?|blob):$/.test(url.protocol) || url.username || url.password)) return;
    if (image) return {image, url, stream:false, key:raw};
    const manifest = !!url && /\.(?:m3u8?|mpd|ism)(?:$|\/)/i.test(url.pathname);
    const stream = !url || url.protocol === 'blob:' || manifest;
    // controlsList describes the built-in file control. A MediaSource URL
    // isn't a file. Only a public page link can be used to resolve that stream.
    if (!stream && media.controlsList?.contains('nodownload')) return;
    return {url, stream, manifest, key:raw || media.srcObject};
  }

  // Tells a picture that somebody posted or published from thumbnails and from the graphics a site
  // is made of, such as icons, avatars, logos and game pieces. Measured on 21 sites: those are small
  // and mostly square (up to 154 px), while pictures can be low but then are wide (236x118). So the
  // area counts, as it shows on the page: a small tile can crop a large picture. A tiny file drawn
  // large is a placeholder, and one drawn again and again at one size belongs to the site. Hidden
  // copies and thumbnails of a picture have other sizes.
  function isPicture(media, src, {width, height}) {
    if (Math.min(width, height) < 100 || width * height < 160 * 160) return false;
    if (/\.svgz?$/i.test(src.url?.pathname)) return false;
    if (!(media instanceof HTMLImageElement)) return true;
    if (Math.min(media.naturalWidth, media.naturalHeight) < 64) return false;
    return [...document.images].filter(img => img.currentSrc === media.currentSrc &&
      img.offsetWidth === media.offsetWidth && img.offsetHeight === media.offsetHeight).length <= 3;
  }

  // Some apps draw a photo as a background and lay the same image over it, transparent.
  function drawnBehind(media) {
    const parent = media instanceof HTMLImageElement && media.currentSrc && media.parentElement;
    return parent && parent.checkVisibility({opacityProperty:true,visibilityProperty:true}) &&
      [...parent.children].some(el => getComputedStyle(el).backgroundImage.includes(media.currentSrc));
  }

  // A viewer can lie over the page without being fixed. What it covers is still in the hit stack.
  function painted(el, media, box) {
    const style = getComputedStyle(el);
    const [, alpha = 1] = style.backgroundColor.match(/^rgba\(.*, ([\d.]+)\)$/) || [];
    const r = el.getBoundingClientRect();
    return alpha * style.opacity > 0.9 && el.checkVisibility({opacityProperty:true}) && !containsAcross(el, media) &&
      r.left <= box.left && r.right >= box.right && r.top <= box.top && r.bottom >= box.bottom;
  }

  function playerItem(media) {
    const card = closestAcross(media, '[data-player-item-id]');
    const id = card?.dataset.playerItemId;
    return id && /^[\w-]{6,80}$/.test(id) && location.pathname.split('/').includes(id) ? card : null;
  }

  function pageFor(media) {
    if (playerItem(media)) return location.href;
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
        if (!local(link) || link.closest(selector) !== item || !containsAcross(container, link)) continue;
        const bookmark = link.relList.contains('bookmark');
        // A standalone post can still have replies rendered as other articles.
        // Its timestamp may be plain text with a generated ID. Require a link
        // back to this exact page, not a profile, quote, or arbitrary feed URL.
        const selfTime = link.pathname === location.pathname && link.search === location.search &&
          !link.hash && /\d{1,2}:\d{2}|\d{1,2}\.\d{2}[^\d]*[·•]/.test(link.textContent.slice(0,80));
        if (!bookmark && !/(?:^|[-_:])(time|timestamp|permalink)$/i.test(link.id) &&
            !selfTime && !link.querySelector('time,[itemprop="datePublished"]')) continue;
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
    const shown = {width:box.width, height:box.height};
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
        shown.height = Math.min(shown.height, el.clientHeight * scale);
      }
      if (style.overflowX !== 'visible') {
        const scale = r.width / (el.offsetWidth || r.width || 1);
        const start = r.left + el.clientLeft * scale;
        left = Math.max(left, start);
        right = Math.min(right, start + el.clientWidth * scale);
        shown.width = Math.min(shown.width, el.clientWidth * scale);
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
        return {bounds:{right, width, top, height, audio, audio_above}, shown, visibleBox:{left, right, top, bottom}};
      }
      if (cover.bottom <= y) { top = Math.max(top, cover.bottom); clippedTop = true; }
      else if (cover.left > x) right = Math.min(right, cover.left);
      else return;
    }
  }

  const isMedia = el => el instanceof HTMLMediaElement || el instanceof HTMLImageElement;
  function mediaUnder(x, y) {
    const stack = document.elementsFromPoint(x,y);
    const hits = new Set();
    for (const el of stack) {
      if (isMedia(el)) hits.add(el);
      if (el.shadowRoot) {
        for (const child of el.shadowRoot.elementsFromPoint(x,y)) {
          if (isMedia(child)) hits.add(child);
        }
      }
    }
    // pointer-events:none excludes the video itself from hit testing.
    if (!hits.size) {
      // Look through just the container behind the controls, not the whole feed.
      for (let parent = stack[0]; parent && parent !== document.body; parent = parent.parentElement) {
        if (parent.childElementCount > 32) break;
        for (const el of parent.children) {
          if (!isMedia(el)) continue;
          const r = el.getBoundingClientRect();
          if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) hits.add(el);
        }
        if (hits.size) break;
      }
    }
    // Backgrounds decorate the page, unless the page itself calls one an image.
    if (!hits.size && stack[0]?.matches('[role="img"]')) hits.add(stack[0]);
    return {stack, hits};
  }

  function shown(media, stack) {
    if (media.checkVisibility?.({opacityProperty:true,visibilityProperty:true}) !== false || drawnBehind(media)) return true;
    // Some players render a separate surface over an opacity-zero video.
    // Only accept it inside the visible card for this exact post.
    const card = playerItem(media);
    return card && media.readyState >= 2 && media.localName === 'video' &&
      media.checkVisibility({visibilityProperty:true}) &&
      card.checkVisibility({opacityProperty:true,visibilityProperty:true}) &&
      containsAcross(card, stack[0]);
  }
  const covered = (media, stack, box) =>
    stack.slice(0, Math.max(0, stack.indexOf(media))).some(el => painted(el, media, box));

  function playerAt(x, y) {
    const {stack, hits} = mediaUnder(x, y);
    // A poster or cover image can be layered over the actual player.
    const ordered = hits.size < 2 ? hits : [...hits].sort((a,b) =>
      (b instanceof HTMLMediaElement) - (a instanceof HTMLMediaElement));
    for (const media of ordered) {
      if (!shown(media, stack)) continue;
      const src = source(media);
      if (!src) continue;
      const box = media.getBoundingClientRect();
      const clips = [];
      const visible = visiblePlayer(media, box, stack[0], x, y, clips);
      if (!visible) continue;
      if (src.image && (!isPicture(media, src, visible.shown) || covered(media, stack, visible.visibleBox))) continue;
      return {media, src, box, visibleBox:visible.visibleBox, clips, bounds:{...visible.bounds, image:!!src.image, local:!!src.inline || src.url?.protocol === 'blob:', stream:src.stream}};
    }
  }

  // For the right-click menu. Nothing is drawn on the media, so small ones count too. A picture can
  // lie over a player, as a poster or as part of the page, so both are offered. What is behind the
  // picture or player that was clicked is not.
  function menuMedia(x, y) {
    const {stack, hits} = mediaUnder(x, y);
    let picture, player;
    for (const media of hits) {
      const plays = media instanceof HTMLMediaElement;
      if (plays ? player : picture !== undefined || player !== undefined) continue;
      if (!shown(media, stack)) continue;
      const src = source(media);
      const usable = src && !coveringLayer(stack[0], media) && (plays ||
        (!/\.svgz?$/i.test(src.url?.pathname) && !covered(media, stack, {left:x, right:x, top:y, bottom:y})));
      const found = usable ? {media, src} : null;
      if (plays) player = found;
      else picture = found;
    }
    return [picture, player].filter(Boolean);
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
      for (const el of clips) {
        resize.observe(el);
        clipChanges.observe(el,{attributes:true,attributeFilter:['style','class']});
      }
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
    if (!current && !videos[0] && !audioPlayers[0] && !document.images[0] &&
        !e.target?.shadowRoot && !e.target?.matches?.('div,span,figure,a,[role="img"]')) {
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
    if (!current && !frame && e.type === 'pointermove' && !isMedia(e.target)) {
      const delay = nextProbe - performance.now();
      if (delay > 0) {
        if (!deferred) deferred = setTimeout(schedule, delay);
        return;
      }
    }
    schedule();
  }
  if (showButton) {
    listen(document, 'load', e => {
      if (pointer && e.target instanceof HTMLImageElement && (!current || current.media === e.target)) schedule();
    });
    listen(document, 'pointerover', point, true);
    listen(document, 'pointermove', point);
    listen(window, 'resize', resetPosition);
    listen(document, 'fullscreenchange', dismiss);
    for (const name of ['scroll','loadedmetadata','playing','durationchange']) {
      listen(window, name, schedule);
    }
  }
  // Look at the time of the click. By the time the menu asks, the page may have moved on.
  listen(window, 'contextmenu', e => {
    if (e.isTrusted) click = {event:e, at:performance.now(), found:menuMedia(e.clientX, e.clientY)};
  });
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
    selected = click = null;
    picked = [];
  });
  // Ventus also sends visibilitychange while waking an already visible WebView.
  listen(document, 'visibilitychange', () => { if (document.hidden) dismiss(); });
  // The clipped button is a sibling HWND. Keep its reference during the handoff.
  if (showButton) listen(document, 'pointerleave', () => {
    stopTracking();
    if (reported) send(null);
    reported = false;
  }, false);

  function newToken() {
    let token;
    do { token = crypto.getRandomValues(new Uint32Array(1))[0] & 0x7fffffff; }
    while (!token || assets.has(token) || recent.has(token) || token === current?.token ||
      token === selected?.token || picked.some(p => p.token === token));
    return token;
  }

  // Keep signed links in the originating frame until selection. Web Crypto
  // is available on secure pages and loopback. Plain HTTP retains URL matching.
  async function lookupKey(raw) {
    if (!crypto.subtle || (raw.length<=512 && !raw.includes('?'))) return raw;
    const bytes=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(raw));
    return 'sha256:'+Array.from(new Uint8Array(bytes),b=>b.toString(16).padStart(2,'0')).join('');
  }
  async function catalog() {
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
      if (/\.(m4s|ts|cmfv|cmfa|m4f|m4vfrag)$/i.test(name) || /^init\.(mp4|m4a)$/i.test(name)) return;
      if (/\.(m3u8?|mpd)$/i.test(name) || /mpegurl|dash\+xml/i.test(mime)) kind = 'Stream';
      else if (!kind) {
        if (/\.(mp4|webm|mov|mkv|ogv)$/i.test(name) || /^video\//.test(mime)) kind = 'Video';
        else if (/\.(m4a|mp3|wav|flac|ogg|opus|aac)$/i.test(name) || /^audio\//.test(mime)) kind = 'Audio';
        else if (/\.(png|jpe?g|gif|avif|webp|bmp|ico)$/i.test(name)) kind = 'Image';
        else return;
      }
      const token = newToken();
      assets.set(token, {url, kind});
      result.push({token, kind, url:url.href, name:(name || kind).slice(0,160), host:url.host});
    }
    const players = document.querySelectorAll('video,audio');
    for (const el of players) {
      if (result.length >= 100) break;
      const src = source(el);
      if (!src || el.controlsList?.contains('nodownload')) {
        const raw = el.currentSrc || el.src;
        if (raw) {
          try {
            if (raw.length>16384) continue;
            const u = new URL(raw, location.href);
            u.hash = '';
            if (!/^https?:$/.test(u.protocol) || seen.has(u.href)) continue;
            seen.add(u.href);
            result.push({blocked:true,url:u.href});
          } catch {}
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
    await Promise.all(result.map(async entry=>{entry.url=await lookupKey(entry.url);}));
    return signal.aborted || catalogPage!==location.href ? [] : result;
  }

  function direct(url, stem, action, publicOnly) {
    if (!['save','commit','idm'].includes(action)) return null;
    url.hash = '';
    if (action === 'idm' || publicOnly || url.origin !== self.origin) return url.href;
    // Register the exact URI with the host before WebView2 starts the transfer.
    // A Content-Disposition filename can otherwise override the suggested name.
    if (action==='save') return {browser:url.href};
    const a = document.createElement('a');
    a.href = url.href;
    const ext = url.pathname.match(/\.(mp4|m4a|webm|ogv|ogg|mp3|aac|flac|opus|wav|mov|mkv|png|jpe?g|gif|avif|webp|bmp|ico)$/i);
    a.download = (stem || 'media') + (ext ? ext[0] : '');
    a.click();
    return true;
  }

  // Only run on a stream click. A watch page can preload UI sounds, blank
  // preview slots and even a second (hidden) player for the next video.
  function streamContext(media) {
    const watch = media.localName === 'video' && !!document.head?.querySelector(
      'meta[property="og:video"],meta[property="og:video:url"],meta[property="og:type"][content^="video."]'
    );
    let background = false;
    const root = media.getRootNode();
    const groups = [videos, audioPlayers];
    if (root !== document) groups.push(root.querySelectorAll('video,audio'));
    for (const group of groups) {
      for (const other of group) {
        if (other === media || other.error) continue;
        const raw = other.currentSrc || other.src;
        if (!raw && !other.srcObject) continue;
        // Independent file-backed sound effects cannot own a video playlist.
        if (media.localName === 'video' && other.localName === 'audio' &&
            !other.srcObject && /\.(mp3|wav|ogg|m4a|aac|flac|opus)(?:[?#]|$)/i.test(raw)) continue;
        if (watch && other.paused &&
            (other.localName === 'audio' || !other.checkVisibility({opacityProperty:true,visibilityProperty:true}))) {
          background = true;
          continue;
        }
        return {ambiguous:true};
      }
    }
    return {watch, background};
  }

  // A second request for a TikTok playback URL can return 403. Keep only
  // the public post's matching MP4, never the other clips preloaded alongside it.
  let playback = null;
  function postInfo() {
    const id = location.pathname.match(/\/video\/(\d+)\/?$/)?.[1];
    if (!id) return;
    const data = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
    if (data?.type !== 'application/json' || data.childNodes.length !== 1 ||
        data.firstChild.length > 2_000_000) return;
    try {
      const item = JSON.parse(data.textContent).__DEFAULT_SCOPE__['webapp.video-detail'].itemInfo.itemStruct;
      const video = item.video;
      if (item.id !== id || item.privateItem || !video.downloadAddr || !Number.isFinite(video.duration)) return;
      const links = new Map([[video.playAddr, Number(video.size)]]);
      for (const variant of (video.bitrateInfo || []).slice(0,32)) {
        const size = Number(variant.PlayAddr?.DataSize);
        for (const url of (variant.PlayAddr?.UrlList || []).slice(0,8)) links.set(url, size);
      }
      return {id, links, duration:video.duration};
    } catch {}
  }

  function observePlayback(response) {
    if (signal.aborted || response.status !== 200 || response.type !== 'cors' ||
        response.bodyUsed || !response.url.startsWith('https://') ||
        !/^video\/mp4(?:;|$)/i.test(response.headers.get('Content-Type')) ||
        response.headers.has('Content-Range') || response.headers.has('Content-Encoding')) return;
    const size = Number(response.headers.get('Content-Length'));
    const limit = 64 * 1024 * 1024;
    if (!Number.isSafeInteger(size) || size < 1024 || size > limit) return;
    let entry = playback;
    if (entry) {
      // The player races two fetches of the same rendition and can cancel
      // either one. Bound both copies together and keep just the winner.
      if (entry.done || entry.url !== response.url || entry.size !== size ||
          entry.pending >= 2 || size * 2 > limit) return;
    } else {
      const info = postInfo();
      if (!info || info.links.get(response.url) !== size) return;
      entry = {id:info.id, url:response.url, size, pending:0, done:false};
      entry.file = new Promise(resolve => { entry.resolve = resolve; });
    }
    const copy = response.clone();
    playback = entry;
    entry.pending++;
    copy.blob().then(async blob => {
      if (blob.size === size && await blob.slice(4,8).text() === 'ftyp') return blob;
    }).catch(()=>null).then(blob=>{
      entry.pending--;
      if (entry.done || (!blob && entry.pending)) return;
      entry.done = true;
      entry.resolve(blob);
      if (!blob && playback === entry) playback = null;
    });
  }

  if (main && location.origin === 'https://www.tiktok.com') {
    onPlayback = observePlayback;
    listen(window, 'pagehide', () => { playback = null; });
    if (window.navigation) listen(window.navigation, 'currententrychange', () => {
      if (playback && !location.pathname.split('/').includes(playback.id)) playback = null;
    });
    signal.addEventListener('abort', () => {
      onPlayback = null;
      playback = null;
    });
  }

  function matchesPost(media, entry) {
    if (!entry || entry !== playback || media.controlsList?.contains('nodownload') ||
        playerItem(media)?.dataset.playerItemId !== entry.id || !Number.isFinite(media.duration)) return false;
    const info = postInfo();
    if (info?.id !== entry.id || !info.links.has(entry.url) || Math.abs(info.duration - media.duration) > 1) return false;
    // A player may switch from MediaSource to a direct rendition. Only use
    // the captured file if that URL is also declared for this exact post.
    const src = media.currentSrc || media.src;
    return !src || src.startsWith('blob:') || info.links.has(src);
  }

  function localFile(candidate, blob) {
    const file = URL.createObjectURL(blob);
    candidate.file = file;
    setTimeout(() => URL.revokeObjectURL(file), 60000);
    return {browser:file};
  }

  async function download(token, action, stem, publicOnly) {
    if (signal.aborted) return null;
    if (action === 'list') return catalog();
    if (assets.has(token)) {
      if (catalogPage !== location.href) return null;
      const {url,kind} = assets.get(token);
      return kind === 'Stream' ? {stream:url.href} : direct(url, stem, action, publicOnly);
    }
    const recentEntry = recent.get(token);
    const candidate = current?.token === token ? current : recentEntry ? recentEntry.candidate :
      picked.find(p => p.token === token) || selected;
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
    selected = action === 'qualities' || action === 'save' ? candidate : null;
    const {url, manifest, stream} = src;
    if (stream && action === 'idm') return null;
    if (action === 'commit' && candidate.file) {
      if (candidate.playback && !matchesPost(media, candidate.playback)) return null;
      return direct(new URL(candidate.file), stem, action, publicOnly);
    }
    const stillSelected = () => !signal.aborted && selected === candidate &&
      candidate.documentUrl === location.href && source(media)?.key === key;
    if (src.image) {
      if (!src.inline) return direct(url, stem, action, publicOnly);
      if (publicOnly || action !== 'save') return null;
      try {
        const blob = await (await fetch(key, {signal})).blob();
        return stillSelected() ? localFile(candidate, blob) : null;
      } catch { return null; }
    }
    if (!manifest && action === 'save' && (!stream || page === location.href) && matchesPost(media, playback)) {
      const entry = playback;
      let timer;
      const blob = await Promise.race([entry.file, new Promise(resolve => {
        timer = setTimeout(()=>resolve(null), 60000);
      })]);
      clearTimeout(timer);
      // MediaSource can be replaced by a direct URL while the file is
      // arriving. Recheck the exact post and the new source before commit.
      if (!blob || signal.aborted || selected !== candidate || candidate.documentUrl !== location.href ||
          !matchesPost(media, entry)) return null;
      const latest = source(media);
      if (!latest || latest.manifest) return null;
      candidate.key = latest.key;
      candidate.page = latest.stream ? pageFor(media) : null;
      candidate.playback = entry;
      return localFile(candidate, blob);
    }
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
      if (!target) return {error:'missing_permalink'};
      // A page can contain unrelated players or a recycled feed item. Never
      // replace an explicit manifest or an individual post with a tab-wide guess.
      if (!manifest && target === location.href && !closestAcross(media,'article,[role="article"]')) {
        const context = streamContext(media);
        if (context.ambiguous) return {error:'multiple_streams'};
        // Don't attribute the hidden player's playlist to the visible video.
        if (context.background) return {stream:target};
        // Bound both the scan and the serialized reply, even if the site
        // increased its resource timing buffer or uses very long signed URLs.
        const entries = performance.getEntriesByType('resource');
        const resources = [], manifests = new Set();
        let remaining = 30000 - target.length;
        for (let i=entries.length-1; i>=Math.max(0, entries.length-512); i--) {
          const r=entries[i];
          if (!/^(fetch|xmlhttprequest|video|audio)$/.test(r.initiatorType) ||
              !/^https?:/.test(r.name) || r.name.length>16384) continue;
          if (/\.(m3u8?|mpd)(?:[?#]|$)/i.test(r.name)) manifests.add(r.name);
          if (manifests.size>1) return context.watch ? {stream:target} : {error:'multiple_streams'};
          const cost = crypto.subtle && (r.name.length>512 || r.name.includes('?')) ? 74 : r.name.length+3;
          if (resources.length>=128 || cost>remaining) continue;
          remaining -= cost;
          resources.push(r.name);
        }
        if (manifests.size) return {stream:manifests.values().next().value};
        const keys = await Promise.all(resources.map(lookupKey));
        if (signal.aborted || candidate.documentUrl !== location.href ||
            source(media)?.key !== key || pageFor(media) !== page) return null;
        return {stream:target,resources:keys,watch:context.watch};
      }
      return {stream:target};
    }
    if (fileBlob && media.controlsList?.contains('nodownload')) return null;
    return direct(url, stem, action, publicOnly);
  }
  // Answers once per right-click, or null if this frame had none or the site opened its own menu.
  // A menu can stay open for long, so its choices are kept until the next one.
  download.clicked = () => {
    const last = click;
    click = null;
    if (!last || last.event.defaultPrevented || performance.now() - last.at > 2000) return null;
    picked = [];
    return last.found.map(({media, src}) => {
      const token = newToken();
      picked.push({media, key:src.key, token, page:src.stream ? pageFor(media) : null, documentUrl:location.href});
      return {token, stream:src.stream, kind:src.image ? 'Image' : media.localName === 'audio' ? 'Audio' : 'Video'};
    });
  };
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
    selected = click = null;
    picked = [];
    assets.clear();
    if (main) delete window.__ventusDownloadMedia;
  };
  if (main) Object.defineProperty(window, '__ventusDownloadMedia', {configurable:true, value:download});
  return download;
}
