// A hint can only affect placement of a matching native request. Never cancel the click.
const LINK_CLICK_SCRIPT: &str = r#"
(() => {
  // Leave embedded frames alone. Listen during bubbling so page handlers can claim clicks.
  if (window !== window.top || !window.chrome?.webview) return;
  const post = window.chrome.webview.postMessage.bind(window.chrome.webview);
  const stringify = JSON.stringify;
  const resolve = URL;
  function openLink(e) {
    if (!e.isTrusted || e.defaultPrevented || e.altKey) return;
    if (e.type === 'auxclick' ? e.button !== 1 : (e.button !== 0 || !e.ctrlKey)) return;
    const link = e.composedPath().find(el => el.matches?.('a[href],area[href]'));
    if (!link || link.hasAttribute('download')) return;
    try {
      const href = link.href;
      const url = typeof href === 'string' ? href : new resolve(href.baseVal, link.baseURI).href;
      if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return;
      post(stringify({__proto__:null, cmd:'link_click_hint', key:'__LINK_KEY__', url, foreground:e.shiftKey === true}));
    } catch (_) {}
  }
  window.addEventListener('click', openLink);
  window.addEventListener('auxclick', openLink);
})();
"#;

fn content_initialization_script(
    _global_zoom: f64,
    ad_block_script: &str,
    fingerprint: bool,
    fingerprint_seed: &str,
    pwd_key: &str,
    pip_key: &str,
) -> std::borrow::Cow<'static, str> {
    let ad_prefix = if ad_block_script.is_empty() {
        String::new()
    } else {
        format!("{}\n", ad_block_script)
    };
    let privacy_prefix = privacy_initialization_script(
        fingerprint,
        fingerprint_seed,
    );
    let script = r#"
(() => {
  const framePress = 'ventus:frame-pointer-down';
  const report = () => window.ipc?.postMessage('{"cmd":"content_pointer_down"}');
  if (window === window.top) {
    // WebView2's main web-message handler receives IPC from the top frame.
    window.addEventListener('message', event => {
      if (event.data === framePress && event.source && event.source !== window &&
          event.source.top === window) report();
    });
  }
  document.addEventListener('pointerdown', event => {
    if (!event.isTrusted || event.button === 2) return;
    if (window === window.top) report();
    else window.top.postMessage(framePress, '*');
  }, {capture: true, passive: true});
})();
(() => {
  let isTop = false;
  try { isTop = window.top === window; } catch (_) {}
  // Iframes get nothing: captcha and sign-in frames must see an untouched page.
  if (!isTop || window.__neuraContentBridgeInstalled) return;
  window.__neuraContentBridgeInstalled = true;
  const post = (payload) => {
    try {
      if (window.ipc && typeof window.ipc.postMessage === 'function') {
        window.ipc.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  };
  // Proxies keep a native function's name, length and "[native code]" toString, so bot
  // checks that probe these APIs do not see a script-defined replacement.
  const wrapNative = (obj, name, apply) => {
    const orig = obj && obj[name];
    if (typeof orig === 'function') obj[name] = new Proxy(orig, {apply});
  };
  // All tabs share one network process. When it dies, files still downloading fail and the
  // page never asks for them again (blank icons, missing styles). Rust calls this in every
  // page after such a crash; only a page that really lost something asks to be reloaded.
  // Also report privacy-safe CSS/JS subresource failures (hostname only, capped per load).
  try {
    const failed = [];
    const MAX_RESOURCE_REPORTS = 20;
    const reportedResources = new Set();
    const parseHttpUrl = raw => {
      try {
        const u = new URL(raw, location.href);
        if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
        return u;
      } catch (_) {
        return null;
      }
    };
    const reportResourceFailure = (resourceType, rawUrl, status, durationMs, protocol, source) => {
      if (reportedResources.size >= MAX_RESOURCE_REPORTS || !rawUrl) return;
      const parsed = parseHttpUrl(rawUrl);
      if (!parsed || !parsed.hostname) return;
      const host = parsed.hostname.slice(0, 128);
      const sameHost = host.toLowerCase() === (location.hostname || '').toLowerCase();
      const isStyle = resourceType === 'stylesheet';
      // Report all stylesheet errors, same-host script errors, and any HTTP >= 400 to avoid third-party adblock noise.
      if (!isStyle && !sameHost && !(status >= 400)) return;
      const dedupeKey = `${resourceType}|${rawUrl}`;
      if (reportedResources.has(dedupeKey)) return;
      reportedResources.add(dedupeKey);
      post({
        cmd: 'content_resource_failed',
        resource_type: resourceType,
        host,
        same_host: sameHost,
        status: Number(status || 0),
        duration_ms: Math.max(0, Math.round(Number(durationMs || 0))),
        protocol: String(protocol || '').slice(0, 16),
        source,
      });
    };
    // Not navigator.userActivation: media keys and notification clicks switch that on too.
    let used = false;
    for (const type of ['pointerdown', 'keydown']) {
      window.addEventListener(type, e => { if (e.isTrusted) used = true; }, {capture: true, passive: true});
    }
    window.addEventListener('error', e => {
      const el = e && e.target;
      if (!el || el === window) return;
      const tag = (el.tagName || '').toUpperCase();
      if (tag === 'LINK' && /\bstylesheet\b/i.test(el.rel || '') && el.href) {
        reportResourceFailure('stylesheet', el.href, 0, 0, '', 'dom_error');
      } else if (tag === 'SCRIPT' && el.src) {
        reportResourceFailure('script', el.src, 0, 0, '', 'dom_error');
      }
    }, true);
    const isStylesheetLink = (url, pathname) => {
      if (/\.css$/i.test(pathname)) return true;
      try {
        const links = document.getElementsByTagName('link');
        for (let i = 0; i < links.length; i++) {
          const l = links[i];
          if (l.href === url && /\bstylesheet\b/i.test(l.rel || '')) return true;
        }
      } catch (_) {}
      return false;
    };
    const note = entries => {
      for (const e of entries) {
        const status = typeof e.responseStatus === 'number' ? e.responseStatus : 0;
        const zeroTransfer = !status && !e.encodedBodySize && !e.transferSize;
        if (zeroTransfer) {
          failed.push({end: performance.timeOrigin + e.responseEnd, type: e.initiatorType});
          if (failed.length > 200) failed.shift();
        }
        const t = e.initiatorType;
        if (t !== 'link' && t !== 'script') continue;
        const parsed = parseHttpUrl(e.name);
        if (!parsed) continue;
        // Opaque cross-origin entries report status=0 and sizes=0 even on HTTP 200;
        // only trust zeroTransfer for same-origin entries (cross-origin failures use dom_error).
        const sameOrigin = parsed.origin === location.origin;
        if (!(status >= 400 || (zeroTransfer && sameOrigin))) continue;
        if (t === 'link' && !isStylesheetLink(e.name, parsed.pathname)) continue;
        const kind = t === 'script' ? 'script' : 'stylesheet';
        reportResourceFailure(kind, e.name, status, e.duration, e.nextHopProtocol, 'perf');
      }
    };
    const watcher = new PerformanceObserver(list => note(list.getEntries()));
    watcher.observe({type: 'resource', buffered: true});
    window.__neuraReportLostFiles = crashedAt => setTimeout(() => {
      note(watcher.takeRecords());
      // Rust can hear about the crash late when its main thread is busy.
      const from = crashedAt - 1500, to = crashedAt + 500;
      const lost = failed.filter(f => f.end >= from && f.end <= to);
      const loaded = performance.getEntriesByType('navigation')[0]?.loadEventStart;
      const loading = !loaded || performance.timeOrigin + loaded >= from;
      // A loaded page retries its own fetches, and reloading one in use would lose work.
      const files = ['css', 'link', 'script', 'img', 'image'];
      const broken = loading ? lost.length > 0 :
        !used && lost.some(f => files.includes(f.type));
      if (broken) post({cmd: 'content_lost_files'});
    }, 500);
  } catch (_) {}
  (() => {
    const Native = window.Notification;
    if (!Native) return;
    let seq = 0;
    const live = {};
    function VN(title, opts) {
      opts = opts || {};
      const id = 'wn' + (++seq) + '_' + Date.now();
      this.title = String(title == null ? '' : title);
      this.body = opts.body || '';
      this.icon = opts.icon || '';
      this.tag = opts.tag || '';
      this.silent = Boolean(opts.silent);
      this.data = opts.data;
      this.dir = opts.dir || 'auto';
      this.lang = opts.lang || '';
      this.onclick = null; this.onclose = null; this.onerror = null; this.onshow = null;
      const L = {click: [], close: [], show: [], error: []};
      this.addEventListener = (t, f) => { if (L[t] && typeof f === 'function') L[t].push(f); };
      this.removeEventListener = (t, f) => { const a = L[t]; if (a) { const i = a.indexOf(f); if (i >= 0) a.splice(i, 1); } };
      this.dispatchEvent = () => true;
      this._fire = (t) => {
        const e = {type: t, target: this};
        try { const h = this['on' + t]; if (typeof h === 'function') h.call(this, e); } catch (_) {}
        (L[t] || []).forEach(f => { try { f.call(this, e); } catch (_) {} });
      };
      this.close = () => { post({cmd: 'web_notification_close', id}); delete live[id]; };
      live[id] = this;
      let icon = '';
      try { if (this.icon) icon = new URL(this.icon, location.href).href; } catch (_) {}
      post({cmd: 'web_notification', id, title: this.title, body: this.body, icon, silent: this.silent});
      setTimeout(() => this._fire('show'), 0);
    }
    window.__neuraNotifClick = (id) => { const n = live[id]; if (n) { n._fire('click'); try { window.focus(); } catch (_) {} } };
    window.__neuraNotifClose = (id) => { const n = live[id]; if (n) { n._fire('close'); delete live[id]; } };
    // permission, requestPermission and maxActions fall through to the native constructor.
    const construct = (_, args) => Object.setPrototypeOf(new VN(...args), Native.prototype);
    try { window.Notification = new Proxy(Native, {construct}); } catch (_) {}
  })();
  // Shared across mediaSession, Document PiP, and Auto-PiP tab lifecycle.
  const __mediaActions = new Map();
  let __autoPipUntil = 0;
  let __sharePipTrack = null;
  const clearSharePip = e => { if (e.isTrusted) __sharePipTrack = null; };
  window.addEventListener('pointerdown', clearSharePip, true);
  window.addEventListener('keydown', clearSharePip, true);
  let __autoVideoPip = null;
  let __videoRequest = null;
  const __liveCaptureTracks = new Set();
  const __trackStream = (stream) => {
    try {
      if (!stream || typeof stream.getTracks !== 'function') return;
      for (const track of stream.getTracks()) {
        if (!track || track.readyState === 'ended') continue;
        __liveCaptureTracks.add(track);
        track.addEventListener('ended', () => __liveCaptureTracks.delete(track), {once: true});
      }
    } catch (_) {}
  };
  const __hasLiveCapture = () => {
    for (const track of __liveCaptureTracks) {
      if (track && track.readyState === 'live') return true;
      __liveCaptureTracks.delete(track);
    }
    return false;
  };
  try {
    if (navigator.mediaDevices) {
      for (const method of ['getUserMedia', 'getDisplayMedia']) {
        if (typeof navigator.mediaDevices[method] === 'function') {
          wrapNative(navigator.mediaDevices, method, (orig, self, args) => {
            const p = Reflect.apply(orig, self, args);
            if (p && typeof p.then === 'function') p.then(stream => {
              __trackStream(stream);
              if (method === 'getDisplayMedia') {
                const track = stream.getVideoTracks()[0];
                const surface = track?.getSettings().displaySurface;
                __sharePipTrack = surface === 'window' || surface === 'monitor' ? track : null;
              }
            }, () => {});
            return p;
          });
        }
      }
    }
  } catch (_) {}
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) window.__neuraAutoPipExit?.();
  });
  (() => {
    // WebView2 drops Document PiP options from WindowFeatures (HasSize=false, Toolbar=true).
    // Forward sanitized size & opener preference right before the native requestWindow call so
    // Rust wraps the matching about:blank NewWindowRequested as an always-on-top PiP window.
    const pipKey = __PIP_KEY__;
    const reportVideo = active => post({cmd: 'pip_video', key: pipKey, active});
    // A handler may return void and finish native entry after we switch back.
    // Retain the request until the actual entry event, not a fixed polling delay.
    if (window.HTMLVideoElement) {
      wrapNative(window.HTMLVideoElement.prototype, 'requestPictureInPicture', (orig, self, args) => {
        const request = Date.now() <= __autoPipUntil ? {video: self, stale: false} : null;
        __autoPipUntil = 0;
        __videoRequest = request;
        const result = Reflect.apply(orig, self, args);
        if (request) result.catch(() => {
          if (__videoRequest === request) __videoRequest = null;
        });
        return result;
      });
    }
    document.addEventListener('enterpictureinpicture', e => {
      if (!e.isTrusted || !document.pictureInPictureElement) return;
      reportVideo(true);
      if (__videoRequest?.video !== e.target) return;
      const stale = __videoRequest.stale;
      __videoRequest = null;
      __autoVideoPip = document.pictureInPictureElement;
      if (stale || !document.hidden) window.__neuraAutoPipExit?.();
    }, true);
    document.addEventListener('leavepictureinpicture', e => {
      if (!e.isTrusted) return;
      __autoVideoPip = null;
      reportVideo(false);
    }, true);
    window.addEventListener('pagehide', () => reportVideo(false));
    try {
      const dpip = window.documentPictureInPicture;
      if (dpip && typeof dpip.requestWindow === 'function') {
        // WebView2 suspends the hidden opener's animation frames. A conference
        // app can be waiting on one of them to mount the entire PiP interface.
        // Keep the opener's real frame ID so cancellation and return still work.
        const frames = new Map();
        const cancel = window.cancelAnimationFrame.bind(window);
        const mirror = (pip, id, callback) => {
          pip.requestAnimationFrame(time => {
            if (!document.hidden || pip.closed || !frames.delete(id)) return;
            cancel(id);
            callback.call(window, time + (pip.performance.timeOrigin - performance.timeOrigin));
          });
        };
        document.addEventListener('visibilitychange', () => {
          const pip = dpip.window;
          if (document.hidden && pip && !pip.closed)
            frames.forEach((callback, id) => mirror(pip, id, callback));
        });
        wrapNative(window, 'requestAnimationFrame', (orig, self, args) => {
          const callback = args[0];
          if (typeof callback !== 'function' || (!__mediaActions.has('enterpictureinpicture') && !dpip.window))
            return Reflect.apply(orig, self, args);
          const id = Reflect.apply(orig, self, [time => {
            if (frames.delete(id)) callback.call(window, time);
          }]);
          frames.set(id, callback);
          if (document.hidden && dpip.window) mirror(dpip.window, id, callback);
          return id;
        });
        wrapNative(window, 'cancelAnimationFrame', (orig, self, args) => {
          frames.delete(Number(args[0]));
          return Reflect.apply(orig, self, args);
        });
        // WebView2 can keep a moved stream's player attached to the hidden
        // opener's compositor. Only watch live videos present before requestWindow.
        const hasLiveVideo = v => v.srcObject?.getVideoTracks?.().some(t => t.readyState === 'live');
        const watchMovedStreams = (pip, videos) => {
          const doc = pip.document;
          const observer = new MutationObserver(check);
          function check() {
            for (const video of videos) {
              if (video.ownerDocument !== doc || !video.isConnected) continue;
              videos.delete(video);
              if (!hasLiveVideo(video)) continue;
              const {parentNode, nextSibling, paused} = video;
              // An inert document forces Blink to release the old player without
              // replacing the element, its event listeners or its MediaStream.
              doc.implementation.createHTMLDocument().adoptNode(video);
              parentNode.insertBefore(video, nextSibling);
              if (!paused) video.play().catch(() => {});
            }
            if (!videos.size) observer.disconnect();
          }
          observer.observe(doc, {childList: true, subtree: true});
          pip.addEventListener('pagehide', () => observer.disconnect(), {once: true});
          check();
        };
        wrapNative(dpip, 'requestWindow', (orig, self, args) => {
          const videos = new Set(Array.from(document.querySelectorAll('video')).filter(hasLiveVideo));
          try {
            const opts = (args && args[0] && typeof args[0] === 'object') ? args[0] : {};
            const dim = v => (typeof v === 'number' && Number.isFinite(v) && v > 0)
              ? Math.min(Math.round(v), 10000) : 0;
            const autoEntered = Date.now() <= __autoPipUntil;
            const fromShare = __sharePipTrack?.readyState === 'live';
            __sharePipTrack = null;
            if (autoEntered) __autoPipUntil = 0;
            post({
              cmd: 'pip_request',
              key: pipKey,
              width: dim(opts.width),
              height: dim(opts.height),
              disallow_return_to_opener: Boolean(opts.disallowReturnToOpener),
              auto_entered: autoEntered,
              from_share: fromShare,
            });
          } catch (_) {}
          const request = Reflect.apply(orig, self, args);
          request.then(pip => {
            if (document.hidden) frames.forEach((callback, id) => mirror(pip, id, callback));
            if (videos.size) watchMovedStreams(pip, videos);
          }).catch(() => {});
          return request;
        });
      }
    } catch (_) {}
  })();
  (() => {
    if (location.origin !== 'https://chatgpt.com') return;
    const stopButton = 'button[data-testid="stop-button"], form[data-chatgpt-composer] button[aria-label="Stop"], button[aria-label="Stop generating"], button[aria-label="Stop streaming"]';
    const copyButton = 'button[data-testid="copy-turn-action-button"], button[aria-label="Copy response"]';
    const assistantTurn = '[data-turn="assistant"], [data-testid^="conversation-turn-"]';
    const latestCompletedReply = () => {
      const copies = document.querySelectorAll(copyButton);
      for (let i = copies.length - 1; i >= 0; i--) {
        const turn = copies[i].closest(assistantTurn);
        const message = turn?.querySelector('[data-message-author-role="assistant"]');
        if (message && copies[i].getClientRects().length) {
          return message.getAttribute('data-message-id') || turn;
        }
      }
      return null;
    };

    let reply = null;
    let checkQueued = false;
    let lastHiddenCheck = 0;
    const checkReply = () => {
      checkQueued = false;
      if (document.hidden) lastHiddenCheck = Date.now();
      const conversation = location.pathname.match(/\/c\/[^/]+/)?.[0] || '';
      const generating = document.querySelector(stopButton);
      if (reply && reply.conversation !== conversation && (reply.conversation || !generating)) {
        reply = null;
        return;
      }
      if (generating) {
        // A new conversation gets its permanent URL after generation starts.
        reply ||= { conversation, previous: latestCompletedReply(), cancelled: false, endedAt: 0 };
        reply.conversation ||= conversation;
        reply.endedAt = 0;
        return;
      }
      if (!reply) return;
      reply.endedAt ||= Date.now();
      const completed = latestCompletedReply();
      if (reply.cancelled || Date.now() - reply.endedAt > 8000) {
        reply = null;
      } else if (completed && completed !== reply.previous) {
        reply = null;
        post({cmd: 'chatgpt_response_ready'});
      }
    };
    document.addEventListener('click', e => {
      if (reply && e.target?.closest?.(stopButton)) reply.cancelled = true;
    }, true);
    // Observe the controls only. The notification does not read or transfer conversation text.
    new MutationObserver(() => {
      if (checkQueued) return;
      checkQueued = true;
      if (document.hidden && Date.now() - lastHiddenCheck >= 150) queueMicrotask(checkReply);
      else setTimeout(checkReply, 150);
    }).observe(document, {childList: true, subtree: true, attributes: true, attributeFilter: ['data-testid', 'aria-label', 'data-message-id']});
    checkReply();
  })();
  const findApi = (() => {
    let q = '';
    let ranges = [];
    let spans = [];
    let idx = -1;
    const sid = '__ventus_find_style';
    const hn = 'ventus-find-match';
    const an = 'ventus-find-active';
    const addStyle = () => {
      if (document.getElementById(sid)) return;
      const el = document.createElement('style');
      el.id = sid;
      el.textContent = '::highlight(ventus-find-match){background:rgba(255,218,68,.72);color:inherit}::highlight(ventus-find-active){background:#ff9f1c;color:#111}.__ventus-find-match{background:rgba(255,218,68,.72);color:inherit;border-radius:2px}.__ventus-find-active{background:#ff9f1c!important;color:#111!important}';
      (document.head || document.documentElement).appendChild(el);
    };
    const useRanges = () => !!(window.CSS && CSS.highlights && typeof Highlight !== 'undefined' && typeof Range !== 'undefined');
    const clearRanges = () => {
      try {
        if (window.CSS && CSS.highlights) {
          CSS.highlights.delete(hn);
          CSS.highlights.delete(an);
        }
      } catch (_) {}
      ranges = [];
    };
    const clearSpans = () => {
      for (const span of spans) {
        const p = span.parentNode;
        if (!p) continue;
        p.replaceChild(document.createTextNode(span.textContent || ''), span);
        try { p.normalize(); } catch (_) {}
      }
      spans = [];
    };
    const clear = () => {
      clearRanges();
      clearSpans();
      idx = -1;
      try {
        const sel = window.getSelection && window.getSelection();
        if (sel) sel.removeAllRanges();
      } catch (_) {}
    };
    const skip = (n) => {
      if (!n || !n.nodeValue || !n.nodeValue.trim()) return true;
      const p = n.parentElement;
      if (!p) return true;
      return !!p.closest('script,style,noscript,textarea,input,select,option,.__ventus-find-match');
    };
    const nodes = () => {
      const root = document.body;
      if (!root || !window.NodeFilter) return [];
      const out = [];
      const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
        acceptNode(n) {
          return skip(n) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
        }
      });
      let n = w.nextNode();
      while (n) {
        out.push(n);
        n = w.nextNode();
      }
      return out;
    };
    const matchRanges = (needle) => {
      const out = [];
      const low = needle.toLowerCase();
      for (const n of nodes()) {
        const text = n.nodeValue || '';
        const hay = text.toLowerCase();
        let at = hay.indexOf(low);
        while (at >= 0) {
          const r = document.createRange();
          r.setStart(n, at);
          r.setEnd(n, at + needle.length);
          out.push(r);
          at = hay.indexOf(low, at + needle.length);
        }
      }
      return out;
    };
    const total = () => ranges.length || spans.length;
    const next = (same, forward) => {
      const n = total();
      if (!n) return -1;
      if (!same || idx < 0) return forward ? 0 : n - 1;
      return (idx + (forward ? 1 : -1) + n) % n;
    };
    const res = (needle) => ({query: needle, total: total(), index: idx >= 0 ? idx + 1 : 0});
    const rangeRect = (r) => {
      const rect = r.getBoundingClientRect();
      if (rect && (rect.width || rect.height)) return rect;
      const rs = r.getClientRects();
      return rs && rs.length ? rs[0] : null;
    };
    const showRange = () => {
      if (idx < 0 || !ranges[idx]) return;
      try {
        const h = new Highlight();
        h.add(ranges[idx]);
        CSS.highlights.set(an, h);
      } catch (_) {}
      try {
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(ranges[idx]);
      } catch (_) {}
      const rect = rangeRect(ranges[idx]);
      if (rect) window.scrollBy({top: rect.top - window.innerHeight * 0.35, left: rect.left - window.innerWidth * 0.35, behavior: 'smooth'});
    };
    const runRanges = (needle, forward) => {
      ranges = matchRanges(needle);
      try {
        const h = new Highlight();
        ranges.forEach(r => h.add(r));
        CSS.highlights.set(hn, h);
      } catch (_) {}
      idx = next(false, forward);
      showRange();
      return res(needle);
    };
    const makeSpans = (needle) => {
      const low = needle.toLowerCase();
      for (const n of nodes()) {
        const text = n.nodeValue || '';
        const hay = text.toLowerCase();
        let at = hay.indexOf(low);
        if (at < 0) continue;
        const frag = document.createDocumentFragment();
        let last = 0;
        while (at >= 0) {
          if (at > last) frag.appendChild(document.createTextNode(text.slice(last, at)));
          const span = document.createElement('span');
          span.className = '__ventus-find-match';
          span.textContent = text.slice(at, at + needle.length);
          spans.push(span);
          frag.appendChild(span);
          last = at + needle.length;
          at = hay.indexOf(low, last);
        }
        if (last < text.length) frag.appendChild(document.createTextNode(text.slice(last)));
        n.parentNode.replaceChild(frag, n);
      }
    };
    const showSpan = () => {
      spans.forEach(s => s.classList.remove('__ventus-find-active'));
      if (idx < 0 || !spans[idx]) return;
      const s = spans[idx];
      s.classList.add('__ventus-find-active');
      try { s.scrollIntoView({block: 'center', inline: 'nearest', behavior: 'smooth'}); } catch (_) {}
      try {
        const r = document.createRange();
        r.selectNodeContents(s);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(r);
      } catch (_) {}
    };
    const runSpans = (needle, forward) => {
      makeSpans(needle);
      idx = next(false, forward);
      showSpan();
      return res(needle);
    };
    const run = (value, forward) => {
      const needle = String(value || '');
      if (!needle) {
        clear();
        q = '';
        return res('');
      }
      const same = needle === q && total() > 0;
      if (same) {
        idx = next(true, forward !== false);
        if (ranges.length) showRange(); else showSpan();
        return res(needle);
      }
      clear();
      q = needle;
      addStyle();
      return useRanges() ? runRanges(needle, forward !== false) : runSpans(needle, forward !== false);
    };
    return {run, clear};
  })();
  window.__neuraFind = findApi;
  const isErrorDoc = () => {
    let h = '';
    try { h = location.href || ''; } catch (_) {}
    return h.indexOf('chrome-error:') === 0 || h.indexOf('chrome://') === 0 || h.indexOf('edge://') === 0;
  };
  const sendProgress = (progress) => {
    if (isTop && !isErrorDoc()) post({cmd:'content_progress', progress, url: location.href});
  };
  const faviconHref = () => {
    const root = document.head || document.documentElement;
    if (!root) return '';
    const icons = Array.from(root.querySelectorAll('link[rel]'));
    for (const token of ['icon', 'apple-touch-icon', 'apple-touch-icon-precomposed', 'mask-icon']) {
      const icon = icons.find(link => (link.getAttribute('rel') || '').toLowerCase().split(/\s+/).includes(token) && link.href);
      if (icon) return icon.href;
    }
    try { return new URL('/favicon.ico', location.href).href; } catch (_) { return ''; }
  };
  let lastHref = location.href;
  let lastMeta = '';
  let metaTimer = 0;
  const sendMetadata = (replace = false) => {
    if (!isTop || isErrorDoc()) return;
    const favicon = faviconHref();
    const title = document.title || location.href;
    const key = location.href + '\n' + title + '\n' + favicon + '\n' + replace;
    if (key === lastMeta) return;
    lastMeta = key;
    post({
      cmd:'content_metadata',
      url: location.href,
      title,
      favicon,
      replace
    });
  };
  let pendingMetaReplace = true;
  const queueMetadata = (replace = false, wait = 50) => {
    if (!replace) pendingMetaReplace = false;
    clearTimeout(metaTimer);
    metaTimer = setTimeout(() => {
      const r = pendingMetaReplace;
      pendingMetaReplace = true;
      sendMetadata(r);
    }, wait);
  };
  let spaTimer = 0;
  const sendLocationChange = (replace = false) => {
    if (!isTop || isErrorDoc()) return;
    const href = location.href;
    if (href === lastHref) {
      setTimeout(() => {
        queueMetadata(replace);
        sendNavState();
      }, 50);
      return;
    }
    lastHref = href;
    clearTimeout(spaTimer);
    queueMetadata(replace, 50);
    sendNavState();
    spaTimer = setTimeout(() => {
      queueMetadata(true, 50);
      sendNavState();
    }, 450);
  };
  const sendNavState = () => {
    if (!isTop) return;
    let canBack = false;
    let canFwd = false;
    try {
      const nav = window.navigation;
      if (nav && typeof nav.canGoBack === 'boolean') {
        canBack = nav.canGoBack;
        canFwd = nav.canGoForward;
      } else if (nav && nav.currentEntry) {
        const idx = nav.currentEntry.index;
        const len = nav.entries ? nav.entries().length : 0;
        canBack = idx > 0;
        canFwd = len > 0 && idx < len - 1;
      } else {
        canBack = history.length > 1;
      }
    } catch(_) {}
    try { post({cmd:'content_nav_state', can_back: canBack, can_forward: canFwd}); } catch(_) {}
  };

  sendProgress(0.12);
  const sendFirstPaint = () => {
    if (!isTop || isErrorDoc()) return;
    const send = () => post({cmd:'content_first_paint', url: location.href});
    try {
      // Wait for the first contentful paint: the first frame of a document that builds
      // itself with script (Google Meet, Gmail) is still empty, and lifting the loading
      // cover then shows a blank page.
      new PerformanceObserver((list, obs) => {
        if (!list.getEntriesByName('first-contentful-paint').length) return;
        obs.disconnect();
        send();
      }).observe({type: 'paint', buffered: true});
    } catch (_) {
      try { requestAnimationFrame(() => requestAnimationFrame(send)); } catch (_) {}
    }
  };
  sendFirstPaint();
  document.addEventListener('readystatechange', () => {
    if (document.readyState === 'interactive') {
      sendProgress(0.65);
      queueMetadata();
    } else if (document.readyState === 'complete') {
      queueMetadata();
      sendNavState();
      sendProgress(0.92);
    }
  });
  window.addEventListener('DOMContentLoaded', () => {
    sendProgress(0.75);
    queueMetadata();
    sendNavState();
  });
  window.addEventListener('load', () => {
    lastMeta = '';
    queueMetadata();
    sendNavState();
    sendProgress(0.96);
  });
  try {
    const watchFavicons = () => {
      const head = document.head;
      if (!head) {
        setTimeout(watchFavicons, 120);
        return;
      }
      const favObs = new MutationObserver(records => {
        for (const r of records) {
          if (r.target && r.target.tagName === 'LINK') {
            queueMetadata(true, 80);
            return;
          }
          for (const n of r.addedNodes || []) {
            if (n.tagName === 'LINK') {
              queueMetadata(true, 80);
              return;
            }
          }
        }
      });
      favObs.observe(head, {subtree:true, childList:true, attributes:true, attributeFilter:['href','rel']});
    };
    watchFavicons();
  } catch (_) {}
  setInterval(() => {
    if (location.href !== lastHref) sendLocationChange(false);
  }, 2000);
  wrapNative(History.prototype, 'pushState', (target, self, args) => {
    const result = Reflect.apply(target, self, args);
    sendLocationChange(false);
    return result;
  });
  wrapNative(History.prototype, 'replaceState', (target, self, args) => {
    const result = Reflect.apply(target, self, args);
    sendLocationChange(true);
    return result;
  });
  window.addEventListener('popstate', () => { sendLocationChange(true); });
  window.addEventListener('hashchange', () => { sendLocationChange(false); });
  setTimeout(sendMetadata, 1200);


  // Drop a link dragged from outside (another browser, the desktop) → open a new tab.
  // Bubble phase + defaultPrevented check so a page's own drop zone wins; editable targets
  // keep native text-insert behavior; file drags are left to the page so uploads still work.
  const dragHasLink = (dt) => {
    if (!dt) return false;
    const t = dt.types || [];
    const has = (x) => Array.prototype.indexOf.call(t, x) !== -1;
    if (has('Files')) return false;
    return has('text/uri-list') || has('text/plain');
  };
  const dropTargetEditable = (el) => !!(el && el.closest && el.closest(
    'input,textarea,select,[contenteditable=""],[contenteditable="true"]'
  ));
  const extractDropUrl = (dt) => {
    if (!dt) return '';
    try {
      let u = (dt.getData('text/uri-list') || '').split('\n').find((l) => l && l[0] !== '#');
      if (!u) u = dt.getData('text/plain') || '';
      u = (u || '').trim();
      if (/^https?:\/\//i.test(u)) return u;
      if (/^[a-z0-9.-]+\.[a-z]{2,}([\/?#]|$)/i.test(u)) return u;
    } catch (_) {}
    return '';
  };
  let __edgeTimer = 0;
  let __neuraInternalDrag = false;
  const __clearEdgeTimer = () => { if (__edgeTimer) { clearTimeout(__edgeTimer); __edgeTimer = 0; } };
  window.addEventListener('dragstart', function() { __neuraInternalDrag = true; }, true);
  window.addEventListener('dragover', function(e) {
    if (e.defaultPrevented || dropTargetEditable(e.target)) { __clearEdgeTimer(); return; }
    if (__neuraInternalDrag) { __clearEdgeTimer(); return; }
    if (!dragHasLink(e.dataTransfer)) { __clearEdgeTimer(); return; }
    e.preventDefault();
    try { e.dataTransfer.dropEffect = 'copy'; } catch (_) {}
    // Dwell at the left window edge for 2s during a drag → open the auto-hide sidebar so the
    // user can drop the link onto it. Rust ignores this unless the sidebar is auto-hide + closed.
    if (e.clientX <= 24) {
      if (!__edgeTimer) {
        __edgeTimer = setTimeout(function() { __edgeTimer = 0; post({cmd:'drag_edge_peek'}); }, 2000);
      }
    } else {
      __clearEdgeTimer();
    }
  }, false);
  window.addEventListener('drop', function(e) {
    __clearEdgeTimer();
    if (e.defaultPrevented || dropTargetEditable(e.target)) return;
    if (__neuraInternalDrag) return;
    const url = extractDropUrl(e.dataTransfer);
    if (!url) return;
    e.preventDefault();
    post({cmd:'open_in_new_tab', url});
  }, false);
  window.addEventListener('dragend', function() {
    __neuraInternalDrag = false;
    __clearEdgeTimer();
    post({cmd:'sidebar_auto_close'});
  }, false);

  // No shortcut or enter-fullscreen messages from here: pages can fake them. Rust gets both
  // natively (attach_accelerators, attach_fullscreen_handler).
  document.addEventListener('keydown', function(e) {
    if (e.key === 'Escape' && window.__neuraContentFullscreen) {
      e.preventDefault();
      e.stopPropagation();
      if (document.fullscreenElement && document.exitFullscreen) {
        try { document.exitFullscreen().catch(function() {}); } catch(_) {}
      }
      post({cmd:'content_fullscreen_change', active:false});
    }
  }, true);
  window.addEventListener('wheel', function(e) {
    if (!e.isTrusted || (!e.ctrlKey && !e.metaKey)) return;
    // Decide after dispatch: pages with their own zoom (Figma, maps) call preventDefault.
    setTimeout(function() {
      if (!e.defaultPrevented) post({cmd:'zoom_delta', delta: e.deltaY < 0 ? 0.1 : -0.1});
    }, 0);
  }, {capture:true, passive:true});
  // Zoom keys reach the page first too (see attach_accelerators); same keys as msg_shortcut.
  window.addEventListener('keydown', function(e) {
    if (!e.isTrusted || !e.ctrlKey || e.altKey || e.repeat) return;
    const k = e.keyCode;
    const zoom = k === 48 || k === 96 ? {cmd:'zoom_reset'}
      : e.shiftKey ? null
      : k === 187 || k === 107 ? {cmd:'zoom_delta', delta:0.1}
      : k === 189 || k === 109 ? {cmd:'zoom_delta', delta:-0.1}
      : null;
    if (!zoom) return;
    setTimeout(function() { if (!e.defaultPrevented) post(zoom); }, 0);
  }, true);

  // Signal Rust when cursor enters the content area so the auto-hide sidebar can close.
  // Chrome's SetWindowRgn clip means WM_MOUSELEAVE never fires when cursor moves between
  // sidebar and content area. Opening at the left edge is watched natively (edge watch).
  let __sbThrottle = false;
  document.addEventListener('mousemove', function(e) {
    // The left edge (top edge for horizontal tabs) opens the bar, so it must not close it again.
    if (!e.isTrusted || e.clientX < 5 || e.clientY < 5 || __sbThrottle) return;
    __sbThrottle = true;
    try { window.ipc.postMessage('{"cmd":"sidebar_auto_close"}'); } catch(_) {}
    setTimeout(function() { __sbThrottle = false; }, 300);
  }, {passive: true, capture: true});

  const contextTextField = el => {
    const field = el?.closest?.('input,textarea');
    if (field) {
      const acceptsText = field.selectionStart !== null || ['email', 'number'].includes(field.type);
      return acceptsText && !field.matches(':disabled') ? field : null;
    }
    if (!el?.isContentEditable) return null;
    while (el.parentElement?.isContentEditable) el = el.parentElement;
    return el;
  };

  let contextTextEdit = null;
  window.__neuraPrepareTextEdit = (id, action) => {
    // No field: copy whatever the page has selected, like Chrome's own menu.
    if (!id) return action === 'copy' && !!window.getSelection()?.toString().trim();
    const edit = contextTextEdit;
    if (!edit || edit.id !== id) return false;
    contextTextEdit = null;
    const {field, start, end, direction, selection, range} = edit;
    if (!field.isConnected || contextTextField(field) !== field) return false;
    if (field.readOnly && (action === 'cut' || action === 'paste')) return false;
    if ((action === 'cut' || action === 'copy') && (field.type === 'password' || !edit.canCopy)) return false;
    field.focus({preventScroll: true});
    if (field.getRootNode().activeElement !== field) return false;
    if (range && field.contains(range.commonAncestorContainer)) {
      selection.removeAllRanges();
      selection.addRange(range);
    } else if (start != null && field.selectionStart != null) {
      field.setSelectionRange(start, end, direction);
    }
    return true;
  };

  const captureContextTextEdit = (field, e) => {
    if (!field) return null;
    const {selectionStart: start, selectionEnd: end, selectionDirection: direction} = field;
    const root = field.getRootNode();
    const selection = field.isContentEditable ? root.getSelection?.() || window.getSelection() : null;
    const selectedRange = selection?.rangeCount ? selection.getRangeAt(0) : null;
    const inField = selectedRange && field.contains(selectedRange.commonAncestorContainer);
    const caret = selection && !inField ? document.caretRangeFromPoint?.(e.clientX, e.clientY) : null;
    const range = inField ? selectedRange.cloneRange() :
      caret && field.contains(caret.commonAncestorContainer) ? caret : null;
    const hasSelection = selection ? inField && !selectedRange.collapsed :
      start != null ? end > start : root.activeElement === field && document.queryCommandEnabled('copy');
    return {
      id: crypto.getRandomValues(new Uint32Array(4)).join('-'), field, start, end, direction,
      selection, range, writable: !field.readOnly, canCopy: field.type !== 'password' && !!hasSelection,
    };
  };

  const __neuraPostContextMenu = function(e, target) {
    const el = target && target.nodeType === 1 ? target : (target && target.parentElement ? target.parentElement : null);
    window.__ventusInspectTarget = el;
    const linkEl = el && el.closest ? el.closest('a[href]') : null;
    const linkUrl = linkEl ? (linkEl.href || '') : '';
    const textField = contextTextField(el);
    let imageSrc = '';
    const tag = el && el.tagName;
    if (tag === 'IMG') {
      imageSrc = el.currentSrc || el.src || '';
    } else if (el && !textField && !linkUrl
        && !['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'CANVAS', 'SVG', 'VIDEO', 'AUDIO'].includes(tag)
        && !(el.closest && el.closest('svg, button, [role="button"]'))
        && ![...el.childNodes].some(n => n.nodeType === 3 && n.data.trim())) {
      // Like Chrome, see through an empty overlay to the image under it (WhatsApp, Instagram).
      for (const n of document.elementsFromPoint(e.clientX, e.clientY)) {
        if (n.tagName === 'IMG') { imageSrc = n.currentSrc || n.src || ''; break; }
        if (n !== el) {
          if ([...n.childNodes].some(c => c.nodeType === 3 && c.data.trim())) break;
          const bg = getComputedStyle(n).backgroundColor;
          const m = bg && bg.match(/rgba?\([^,]+,[^,]+,[^,]+(?:,\s*([\d.]+))?\)/);
          if (m && (m[1] === undefined || parseFloat(m[1]) >= 0.85)) break;
        }
      }
    }
    let pipVideo = el && el.closest ? el.closest('video') : null;
    if (!pipVideo) {
      for (const n of document.elementsFromPoint(e.clientX, e.clientY)) {
        if (n.tagName === 'VIDEO') { pipVideo = n; break; }
      }
    }
    const hasVideo = !!(pipVideo && document.pictureInPictureEnabled
      && !pipVideo.disablePictureInPicture
      && (pipVideo.readyState >= 1 || pipVideo.videoWidth > 0));
    window.__ventusPipTarget = hasVideo ? pipVideo : null;
    const videoInPip = !!(hasVideo && document.pictureInPictureElement === pipVideo);
    contextTextEdit = captureContextTextEdit(textField, e);
    const editor = contextTextEdit && {
      id: contextTextEdit.id, writable: contextTextEdit.writable, canCopy: contextTextEdit.canCopy,
    };
    const sel = !editor && window.getSelection ? window.getSelection().toString().trim() : '';
    post({
      cmd: 'context_menu',
      x: e.clientX,
      y: e.clientY,
      link_url: linkUrl,
      image_src: imageSrc,
      // Only for the menu's label and web search; Copy uses the live selection. A cut emoji
      // leaves half a character, which Rust rejects along with the whole menu.
      selected_text: sel.slice(0, 300).replace(/[\ud800-\udbff]$/, ''),
      editor,
      page_url: location.href,
      can_back: history.length > 1,
      has_video: hasVideo,
      video_in_pip: videoInPip
    });
  };
  // As in other browsers, only preventDefault keeps this menu closed. Capture sees the click even
  // when the site stops the event, and a menu the page asks for in script does not count.
  window.addEventListener('contextmenu', function(e) {
    if (!e.isTrusted) return;
    const target = (e.composedPath && e.composedPath()[0]) || e.target;
    setTimeout(function() {
      if (e.defaultPrevented) return;
      __neuraPostContextMenu(e, target);
    }, 0);
  }, true);

  // Audio/video playback detection — reports tab_audio_state to Rust via IPC so the
  // sidebar can show a speaker indicator and allow mute from the tab list.
  if (isTop) {
    let __audioPlaying = false;
    let __mediaActive = false;
    let __hadMediaPlayback = false;
    let __lastMediaKey = '';
    const __trackedMedia = new Set();
    try {
      if (window.HTMLMediaElement && HTMLMediaElement.prototype) {
        wrapNative(HTMLMediaElement.prototype, 'play', (orig, self, args) => {
          if (self) {
            if (__trackedMedia.size > 32) {
              for (const el of __trackedMedia) {
                if (!el.isConnected && (el.paused || el.ended)) __trackedMedia.delete(el);
              }
            }
            __trackedMedia.add(self);
          }
          return orig.apply(self, args);
        });
      }
      if (navigator.mediaSession) {
        wrapNative(navigator.mediaSession, 'setActionHandler', (orig, self, args) => {
          const action = args && args[0];
          const handler = args && args[1];
          if (action) {
            if (typeof handler === 'function') __mediaActions.set(action, handler);
            else __mediaActions.delete(action);
          }
          try { return orig.apply(self, args); } catch (_) { return undefined; }
        });
      }
    } catch (_) {}
    const __collectMedia = () => {
      const seen = new Set(document.querySelectorAll('audio,video'));
      for (const el of __trackedMedia) {
        if (el.isConnected || (!el.paused && !el.ended)) seen.add(el);
        else __trackedMedia.delete(el);
      }
      return Array.from(seen);
    };
    const __pickArtwork = (list) => {
      if (!list || !list.length) return '';
      const best = Array.from(list).reduce((acc, item) => {
        const src = item && item.src ? String(item.src).trim() : '';
        if (!src) return acc;
        let href = '';
        try {
          const u = new URL(src, location.href);
          if (!/^https?:$/i.test(u.protocol)) return acc;
          href = u.href;
        } catch (_) { return acc; }
        const m = (item.sizes ? String(item.sizes) : '').match(/(\d+)\s*[xX]\s*(\d+)/);
        const score = m ? Number(m[1]) * Number(m[2]) : 0;
        return score >= acc.score ? { score, href } : acc;
      }, { score: -1, href: '' });
      return best.href;
    };
    const __cleanDocTitle = () => (document.title || '').replace(/^[\u25B6\u23F8]\s*/, '').trim();
    const __syncMediaSession = function(all) {
      const playingEl = all.find(m => !m.paused && !m.ended && m.readyState > 1);
      const pausedEl = !playingEl && all.find(m => m.paused && !m.ended && m.currentTime > 0 && m.readyState > 1);
      if (playingEl) __hadMediaPlayback = true;
      const ms = navigator.mediaSession;
      const msState = ms && ms.playbackState ? ms.playbackState : 'none';
      const meta = ms && ms.metadata ? ms.metadata : null;
      if (!all.length && msState === 'none') __hadMediaPlayback = false;
      let state = 'none';
      if (playingEl || msState === 'playing') {
        __hadMediaPlayback = true;
        state = 'playing';
      } else if ((msState === 'paused' && (meta || __hadMediaPlayback)) || (__hadMediaPlayback && pausedEl)) {
        state = 'paused';
      }
      const title = state === 'none' ? '' : ((meta && meta.title ? String(meta.title).trim() : '') || __cleanDocTitle() || location.hostname.replace(/^www\./, '') || 'Ventus');
      const artist = state === 'none' ? '' : ((meta && meta.artist ? String(meta.artist).trim() : '') || location.hostname.replace(/^www\./, ''));
      const album = state === 'none' ? '' : (meta && meta.album ? String(meta.album).trim() : '');
      const artwork = state === 'none' ? '' : __pickArtwork(meta && meta.artwork);
      const can_next = __mediaActions.has('nexttrack');
      const can_prev = __mediaActions.has('previoustrack');
      const key = [state, title, artist, album, artwork, can_next ? 1 : 0, can_prev ? 1 : 0].join('\n');
      if (key !== __lastMediaKey) {
        __lastMediaKey = key;
        post({cmd:'media_session_update', state, title, artist, album, artwork, can_next, can_prev});
      }
    };
    window.__neuraMediaAction = (action) => {
      try {
        const fn = __mediaActions.get(action);
        if (typeof fn === 'function') {
          fn({action});
          setTimeout(() => __syncMediaSession(__collectMedia()), 120);
          return;
        }
        const all = __collectMedia();
        if (action === 'play') {
          const target = all.find(m => m.paused && !m.ended && m.currentTime > 0) || all.find(m => m.paused && !m.ended);
          if (target && typeof target.play === 'function') target.play().catch(() => {});
        } else if (action === 'pause') {
          all.forEach(m => { if (!m.paused && typeof m.pause === 'function') m.pause(); });
        } else if (action === 'stop') {
          all.forEach(m => { if (!m.paused && typeof m.pause === 'function') m.pause(); });
          __hadMediaPlayback = false;
          __lastMediaKey = '';
          post({cmd:'media_session_update', state:'none', title:'', artist:'', album:'', artwork:'', can_next:false, can_prev:false});
          return;
        }
        setTimeout(() => __syncMediaSession(__collectMedia()), 120);
      } catch (_) {}
    };
    window.__neuraCanAutoPip = () => {
      if (!document.hidden || !__mediaActions.has('enterpictureinpicture')
          || window.documentPictureInPicture?.window || document.pictureInPictureElement
          || __videoRequest) return false;
      return __hasLiveCapture()
        || __collectMedia().some(m => !m.paused && !m.ended && m.readyState > 1)
        || navigator.mediaSession?.playbackState === 'playing';
    };
    // Tao can finish switching before WebView2 delivers visibilitychange.
    window.__neuraPrepareAutoPip = () => {
      if (!__mediaActions.has('enterpictureinpicture')) return false;
      if (document.hidden) return window.__neuraCanAutoPip();
      return new Promise(resolve => {
        const finish = () => {
          if (!document.hidden) return;
          clearTimeout(expiry);
          document.removeEventListener('visibilitychange', finish);
          resolve(window.__neuraCanAutoPip());
        };
        const expiry = setTimeout(() => {
          document.removeEventListener('visibilitychange', finish);
          resolve(false);
        }, 2000);
        document.addEventListener('visibilitychange', finish);
      });
    };
    window.__neuraAutoPipEnter = () => {
      try {
        if (!window.__neuraCanAutoPip()) return false;
        const fn = __mediaActions.get('enterpictureinpicture');
        __autoPipUntil = Date.now() + 2000;
        const ret = fn({action: 'enterpictureinpicture', reason: 'contentoccluded'});
        if (ret && typeof ret.then === 'function') ret.then(undefined, () => {});
        return true;
      } catch (_) { __autoPipUntil = 0; return false; }
    };
    window.__neuraAutoPipExit = () => {
      __autoPipUntil = 0;
      if (__videoRequest) __videoRequest.stale = true;
      if (!__autoVideoPip || document.pictureInPictureElement !== __autoVideoPip) return false;
      __autoVideoPip = null;
      document.exitPictureInPicture().catch(() => {});
      return true;
    };
    const __checkAudio = function() {
      const all = __collectMedia();
      if (!all.length && !__audioPlaying && !__mediaActive && !__lastMediaKey) return;
      const audible = all.some(function(m) { return !m.paused && !m.muted && !m.ended && m.readyState > 2; });
      const active = audible || all.some(function(m) {
        if (m.tagName !== 'VIDEO' || m.paused || m.ended || m.readyState < 3) return false;
        const r = m.getBoundingClientRect();
        return (r.width * r.height) >= 30000;
      });
      if (audible !== __audioPlaying || active !== __mediaActive) {
        __audioPlaying = audible;
        __mediaActive = active;
        post({cmd:'tab_audio_state', playing: audible, active: active});
      }
      __syncMediaSession(all);
    };
    let __audioTimer = 0;
    const __scheduleAudio = () => {
      if (__audioTimer) return;
      if (document.hidden) {
        __audioTimer = -1;
        queueMicrotask(() => { if (__audioTimer === -1) { __audioTimer = 0; __checkAudio(); } });
      } else {
        __audioTimer = setTimeout(() => { __audioTimer = 0; __checkAudio(); }, 150);
      }
    };
    window.addEventListener('pagehide', () => {
      if (__audioTimer > 0) clearTimeout(__audioTimer);
      __audioTimer = 0;
      __hadMediaPlayback = false;
      if (__lastMediaKey) {
        __lastMediaKey = '';
        post({cmd:'media_session_update', state:'none', title:'', artist:'', album:'', artwork:'', can_next:false, can_prev:false});
      }
    });
    // 'playing'/'waiting'/'loadeddata' matter for livestreams: a stream that rebuffers fires
    // 'waiting' then 'playing' (not 'play') when it resumes, so without these the keep-alive
    // state could stay stale across a stall.
    ['play','playing','pause','ended','waiting','volumechange','ratechange','loadeddata','emptied','seeked']
      .forEach(function(ev){ document.addEventListener(ev, __scheduleAudio, true); });
    setInterval(__checkAudio, 3000);
  }
})();
(() => {
  try { if (window.top !== window) return; } catch (_) { return; }
  if (window.__ventusPwd) return;
  const pwdKey = __PWD_KEY__;
  const toJson = JSON.stringify;
  // Post to WebView2 directly, captured before page scripts run: window.ipc looks up
  // window.chrome.webview.postMessage on every send, so a page that replaced it would read the key.
  const webview = window.chrome && window.chrome.webview;
  const sendIpc = webview && typeof webview.postMessage === 'function'
    ? webview.postMessage.bind(webview)
    : null;
  // Null prototype: JSON.stringify must not call a page's Object.prototype.toJSON on the keyed message.
  const post = (o) => { try { sendIpc && sendIpc(toJson({ __proto__: null, ...o, key: pwdKey })); } catch (_) {} };
  const vis = (el) => {
    if (!el) return false;
    const s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden') return false;
    const r = el.getBoundingClientRect();
    return r.width > 4 && r.height > 4;
  };
  const hasAnyPw = () => !!document.querySelector('input[type=password]');
  const pwFields = () => {
    const raw = document.querySelectorAll('input[type=password]');
    if (!raw.length) return [];
    return Array.prototype.slice.call(raw).filter(vis);
  };
  const userFor = (pw) => {
    const scope = pw.form || document;
    const inputs = Array.prototype.slice.call(scope.querySelectorAll('input'));
    const pi = inputs.indexOf(pw);
    for (let i = pi - 1; i >= 0; i--) {
      const el = inputs[i];
      const t = (el.type || 'text').toLowerCase();
      if ((t === 'text' || t === 'email' || t === 'tel') && vis(el)) return el;
    }
    const g = scope.querySelector('input[autocomplete="username"], input[type="email"], input[name*="user" i], input[name*="email" i], input[id*="user" i], input[id*="email" i]');
    return (g && vis(g)) ? g : null;
  };
  const setVal = (el, val) => {
    if (!el) return;
    try {
      const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, val);
    } catch (_) { el.value = val; }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };
  // Sign-up and change-password fields: marked new-password, or password + confirm
  // (2 fields) / current + new + confirm (3 fields) in the same form.
  const newFields = (prePws) => {
    const pws = prePws || pwFields();
    if (!pws.length) return [];
    const marked = pws.filter((p) => /new-password/i.test(p.getAttribute('autocomplete') || ''));
    if (marked.length) {
      // Confirm fields often have no hint: take the rest of the form from the first marked field.
      const form = marked[0].form || document;
      const same = pws.filter((p) => (p.form || document) === form);
      return same.slice(same.indexOf(marked[0]))
        .filter((p) => !/current-password/i.test(p.getAttribute('autocomplete') || ''));
    }
    const scope = pws[0] && (pws[0].form || document);
    const same = pws.filter((p) => (p.form || document) === scope);
    if (same.length === 2) return same;
    if (same.length === 3) return same.slice(1);
    return [];
  };
  Object.defineProperty(window, '__ventusPwd', {
    value: Object.freeze({
      fill: (username, password) => {
        const pws = pwFields();
        if (!pws.length) return;
        const pw = pws[0];
        const u = userFor(pw);
        if (u && username) setVal(u, username);
        if (password) setVal(pw, password);
      },
      fillNew: (password) => {
        for (const p of newFields()) setVal(p, password);
      }
    }),
    writable: false,
    configurable: false
  });
  // Like Chromium, offer saved or strong passwords when the user moves into a credential
  // field, every time they do; nothing is offered on page load.
  // Which offer a field gets: 'new' (strong password), 'fill' (saved login) or ''.
  const kind = (el) => {
    if (!el || el.tagName !== 'INPUT' || !hasAnyPw() || !vis(el)) return '';
    const pws = pwFields();
    if (!pws.length) return '';
    const fresh = newFields(pws);
    if (fresh.includes(el)) return 'new';
    return pws.some((p) => !fresh.includes(p) && (p === el || userFor(p) === el)) ? 'fill' : '';
  };
  // The field's box lets the browser hang the offer right under it, like Chromium's dropdown.
  let offered = false;
  let offeredEl = null;
  let offeredKind = '';
  let offeredAt = 0;
  let tabAt = 0;
  const hide = () => {
    if (!offered) return;
    offered = false;
    offeredEl = null;
    offeredKind = '';
    post({ cmd: 'pwd_offer_hide' });
  };
  // Only a click or Tab counts: scripted focus (autofocus, page code) must not pop the offer.
  const offer = (rawEl) => {
    const el = (rawEl && rawEl.closest && rawEl.closest('label')?.control) || rawEl;
    const k = kind(el);
    if (!k) return false;
    const now = Date.now();
    if (el === offeredEl && now - offeredAt < 400) return offered;
    if (offered && offeredKind && offeredKind !== k) hide();
    offeredAt = now;
    offeredEl = el;
    offeredKind = k;
    const r = el.getBoundingClientRect();
    const field = { left: r.left, top: r.top, width: r.width, height: r.height };
    post({ cmd: k === 'new' ? 'pwd_signup_form' : 'pwd_fill_request', field });
    offered = true;
    return true;
  };
  document.addEventListener('pointerdown', (e) => {
    if (!e.isTrusted || e.button !== 0) return;
    if (!offer(e.target)) hide();
  }, true);
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Tab') tabAt = Date.now();
    else if (e.key === 'Escape') hide();
  }, true);
  document.addEventListener('focusin', (e) => {
    if (e.isTrusted && Date.now() - tabAt < 300) offer(e.target);
  }, true);
  // Leaving the field inside the page closes the offer. A blur from clicking the browser UI
  // (the offer itself) leaves document.hasFocus() false, so it stays open for that click.
  document.addEventListener('focusout', () => {
    setTimeout(() => { if (document.hasFocus() && !kind(document.activeElement)) hide(); }, 0);
  }, true);
  // The offer is pinned where the field was; once it moves, close it like Chromium does.
  // Focusing a field can scroll it into view; that scroll must not close the fresh offer.
  window.addEventListener('scroll', () => { if (Date.now() - offeredAt > 250) hide(); }, { capture: true, passive: true });
  // No 'resize' hide: WebView2 fires resize when the page regains focus. The chrome
  // repositions the offer on layout changes instead.
  window.addEventListener('pagehide', hide);
  const capture = () => {
    if (!hasAnyPw()) return;
    const pws = pwFields();
    if (!pws.length) return;
    const pw = newFields(pws).filter((p) => p.value)[0] || pws.filter((p) => p.value)[0] || pws[0];
    if (!pw.value) return;
    const u = userFor(pw);
    post({ cmd: 'pwd_capture', username: u ? u.value : '', password: pw.value });
  };
  // Only the user's own submit, click or Enter: a page's synthetic events must not raise the
  // save-password offer with values it chose.
  document.addEventListener('submit', (e) => { if (e.isTrusted) capture(); }, true);
  document.addEventListener('click', (e) => {
    if (!e.isTrusted || !hasAnyPw()) return;
    const t = e.target;
    const b = t && t.closest && t.closest('button, input[type=submit], input[type=button], [role=button]');
    if (b) setTimeout(capture, 60);
  }, true);
  document.addEventListener('keydown', (e) => {
    if (e.isTrusted && e.key === 'Enter' && e.target && e.target.tagName === 'INPUT' && hasAnyPw()) setTimeout(capture, 60);
  }, true);
})();
"#;
    let pwd_key_json = serde_json::to_string(pwd_key).unwrap_or_else(|_| "\"\"".to_string());
    let pip_key_json = serde_json::to_string(pip_key).unwrap_or_else(|_| "\"\"".to_string());
    let script = script
        .replace("__PWD_KEY__", &pwd_key_json)
        .replace("__PIP_KEY__", &pip_key_json);
    if ad_prefix.is_empty() && privacy_prefix.is_empty() {
        return std::borrow::Cow::Owned(script);
    }
    let mut out = String::with_capacity(ad_prefix.len() + privacy_prefix.len() + script.len());
    out.push_str(&ad_prefix);
    out.push_str(&privacy_prefix);
    out.push_str(&script);
    std::borrow::Cow::Owned(out)
}

fn privacy_initialization_script(
    fingerprint: bool,
    fingerprint_seed: &str,
) -> String {
    if fingerprint {
        let seed_json =
            serde_json::to_string(fingerprint_seed).unwrap_or_else(|_| "\"\"".to_string());
        r#"
(() => {
  // Captcha and sign-in iframes read canvas to verify the browser; noise there fails them.
  try { if (window.top !== window) return; } catch (_) { return; }
  if (window.__neuraPrivacyFp) return;
  window.__neuraPrivacyFp = true;
  const fpProfileSeed = __FINGERPRINT_SEED__;
  const fpHash = value => {
    let h = 2166136261 >>> 0;
    const s = String(value || '');
    for (let i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return h >>> 0;
  };
  const fpSeed = fpHash(fpProfileSeed + '|' + location.origin);
  const fpDelta = i => {
    let h = (fpSeed ^ Math.imul(i + 0x9e3779b9, 2654435761)) >>> 0;
    h ^= h >>> 13;
    h = Math.imul(h, 0x85ebca6b) >>> 0;
    h ^= h >>> 16;
    return (h % 3) - 1;
  };
  const noise = data => {
    if (!data || !data.length) return;
    const step = Math.max(4, Math.floor(data.length / 64));
    for (let i = 0; i < data.length; i += step) {
      const n = fpDelta(i);
      data[i] = (data[i] + n + 256) & 255;
      if (i + 1 < data.length) data[i + 1] = (data[i + 1] - n + 256) & 255;
    }
  };
  const noiseImage = img => {
    try { if (img && img.data) noise(img.data); } catch (_) {}
    return img;
  };
  const cloneCanvas = canvas => {
    const c = document.createElement('canvas');
    c.width = canvas.width;
    c.height = canvas.height;
    const ctx = c.getContext('2d', {willReadFrequently:true});
    if (!ctx) return null;
    ctx.drawImage(canvas, 0, 0);
    try {
      const img = ctx.getImageData(0, 0, c.width, c.height);
      noiseImage(img);
      ctx.putImageData(img, 0, 0);
    } catch (_) {
      return null;
    }
    return c;
  };
  // A Proxy keeps the native name, length and toString, so the patch itself is not a tell.
  const patch = (obj, name, fn) => {
    try {
      const orig = obj && obj[name];
      if (typeof orig !== 'function') return;
      const wrapped = fn(orig);
      obj[name] = new Proxy(orig, {apply: (_, self, args) => wrapped.apply(self, args)});
    } catch (_) {}
  };
  patch(window.CanvasRenderingContext2D && window.CanvasRenderingContext2D.prototype, 'getImageData', orig => function() {
    return noiseImage(orig.apply(this, arguments));
  });
  patch(window.HTMLCanvasElement && window.HTMLCanvasElement.prototype, 'toDataURL', orig => function() {
    const c = cloneCanvas(this);
    return orig.apply(c || this, arguments);
  });
  patch(window.HTMLCanvasElement && window.HTMLCanvasElement.prototype, 'toBlob', orig => function() {
    const c = cloneCanvas(this);
    return orig.apply(c || this, arguments);
  });
  const patchGl = proto => {
    if (!proto) return;
    patch(proto, 'readPixels', orig => function() {
      const result = orig.apply(this, arguments);
      const pixels = arguments[6];
      if (pixels && typeof pixels.length === 'number') noise(pixels);
      return result;
    });
  };
  patchGl(window.WebGLRenderingContext && WebGLRenderingContext.prototype);
  patchGl(window.WebGL2RenderingContext && WebGL2RenderingContext.prototype);
})();
"#
        .replace("__FINGERPRINT_SEED__", &seed_json)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod content_menu_tests {
    use super::*;

    fn script() -> String {
        content_initialization_script(1.0, "", false, "test-seed", "test-pwd-key", "test-pip-key")
            .into_owned()
    }

    #[test]
    fn content_script_hooks_document_pip_and_video_context_menu() {
        let script = script();
        assert!(script.contains("window.documentPictureInPicture"));
        assert!(script.contains("cmd: 'pip_request'"));
        assert!(script.contains("auto_entered: autoEntered"));
        assert!(script.contains("window.__neuraAutoPipEnter"));
        assert!(script.contains("window.__neuraAutoPipExit"));
        assert!(script.contains("'getUserMedia', 'getDisplayMedia'"));
        assert!(script.contains("has_video: hasVideo"));
        assert!(script.contains("window.__ventusPipTarget"));
        assert!(!script.contains("__PIP_KEY__"));
    }

    #[test]
    fn content_context_menu_respects_page_prevent_default() {
        let script = script();
        assert!(script.contains("window.addEventListener('contextmenu'"));
        assert!(script.contains("if (e.defaultPrevented) return;"));
    }

    #[test]
    fn content_script_leaves_window_resize_to_native_frame() {
        let script = script();
        assert!(!script.contains("RESIZE_ZONE"));
        assert!(!script.contains("begin_resize"));
        assert!(!script.contains("document.documentElement.clientWidth"));
        assert!(script.contains("drag_edge_peek"));
        assert!(script.contains("sidebar_auto_close"));
    }

    #[test]
    fn spa_location_change_updates_metadata_without_load_spinner() {
        let script = script();
        assert!(!script.contains("cmd:'content_load_start'"));
        assert!(script.contains("let pendingMetaReplace = true;"));
        assert!(script.contains("queueMetadata(replace, 50);"));
    }

    #[test]
    fn content_script_reports_failed_css_and_js_resources_safely() {
        let script = script();
        assert!(script.contains("content_resource_failed"));
        assert!(script.contains("MAX_RESOURCE_REPORTS"));
        assert!(script.contains("addEventListener('error'"));
        assert!(script.contains("new URL("));
        assert!(script.contains(".hostname"));
        // Cross-origin PerformanceResourceTiming opaque entries have responseStatus/sizes === 0
        // even on HTTP 200; perf zeroTransfer reporting must be restricted to same-origin.
        assert!(script.contains("sameOrigin"));
        assert!(script.contains("isStylesheetLink"));
        assert!(!script.contains("t === 'css'"));
        assert!(!script.contains("${status}|${rawUrl}"));
    }
}

/// Blurs a strip of the website under the floating sidebar, or removes it. Resolves once the
/// change is on screen: to true if the strip is drawn. `width` is in physical pixels, as page zoom
/// changes the page's own. The strip never moves: the sidebar covers it on the way in and out.
/// It sits in the top layer, takes no input, and removes itself if the pulses stop.
/// Keep the filters in step with `#sidebar-still` in chrome.html.
fn sidebar_frost_script(show: bool, light: bool, width: f64) -> String {
    let tone = if light { "contrast(.4) brightness(1.6)" } else { "brightness(.5)" };
    format!("({SIDEBAR_FROST_SCRIPT})({show}, {width}, '{tone}')")
}

const SIDEBAR_FROST_SCRIPT: &str = r#"async (show, px, tone) => {
  let el = document.querySelector('ventus-frost');
  const frames = async (n) => { while (n--) await new Promise(requestAnimationFrame); };
  if (!show) {
    if (!el) return false;
    el.drop();
    await frames(2);
    return false;
  }
  // React and others that hydrate a whole document stumble over a stranger in it, except at the
  // end of a finished body.
  if (document.readyState === 'loading' || !(document.body instanceof HTMLBodyElement)) return false;
  const isNew = !el;
  if (isNew) {
    el = document.createElement('ventus-frost');
    el.popover = 'manual';
    el.setAttribute('aria-hidden', 'true');
    const lost = new MutationObserver(() => { if (!el.isConnected) el.raise(); });
    const opened = (e) => { if (e.target !== el && e.newState === 'open' && el.isConnected) el.raise(); };
    // Page zoom changes how many of the page's pixels the sidebar covers.
    el.fit = () => el.style.setProperty('width', el.px / devicePixelRatio + 'px', 'important');
    // Back above whatever the page opened, and back in the page if it was thrown out, even with
    // its whole body. Limited per pulse, so a page that fights it cannot loop.
    el.raise = () => {
      if (!document.body || el.raises++ > 5) return;
      if (!el.isConnected) {
        document.body.append(el);
        lost.observe(document.body, {childList: true});
      } else if (el.matches(':popover-open')) el.hidePopover();
      el.showPopover();
    };
    el.drop = () => {
      clearTimeout(el.expiry);
      lost.disconnect();
      document.removeEventListener('toggle', opened, true);
      removeEventListener('resize', el.fit);
      el.remove();
    };
    lost.observe(document.documentElement, {childList: true});
    document.addEventListener('toggle', opened, true);
    addEventListener('resize', el.fit);
  }
  el.raises = 0;
  el.px = px;
  // Some sites (Tokopedia) replace popovers with their own, which never reach the top layer. There
  // the z-index keeps the strip above sticky headers; only a real modal dialog still covers it.
  el.style.cssText = 'all:initial!important;display:block!important;position:fixed!important;inset:0 auto 0 0!important;z-index:2147483647!important;'
    + 'height:auto!important;pointer-events:none!important;'
    + 'backdrop-filter:blur(22px) saturate(160%) ' + tone + '!important';
  el.fit();
  el.raise();
  clearTimeout(el.expiry);
  el.expiry = setTimeout(el.drop, 3000);
  // The frame with the strip in it reaches the screen a little after its callback, and later
  // still in a tab that was just shown.
  await frames(isNew ? 5 : 3);
  return el.matches(':popover-open');
}"#;
