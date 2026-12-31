// Installed at document creation in each WebView2 frame. Only the top document
// receives commands from Rust. A private port connects each child to its parent.
// No URLs, tokens, or download commands are broadcast through window messages.
(() => {
  const main = window === top;
  if (!/^https?:$/.test(location.protocol) && (main || location.protocol !== 'about:')) return;
  const key = '__VENTUS_MEDIA_KEY__';
  const children = new Map(), routes = new Map(), listRoutes = new Map(), pending = new Map();
  const post = Function.call.bind(MessagePort.prototype.postMessage);
  let upstream, detector, enabled = false, button = false, sequence = 0;
  let active, raf;
  // TikTok caches fetch before DOMContentLoaded. A later wrapper can see
  // only the duplicate preview request which the player cancels mid-transfer.
  // Leave the request, its abort signal and the returned promise untouched.
  let onPlayback;
  if (main && location.origin === 'https://www.tiktok.com') {
    window.fetch = new Proxy(window.fetch, {apply(target, receiver, args) {
      const result = Reflect.apply(target, receiver, args);
      if (enabled) result.then(response => onPlayback?.(response)).catch(()=>{});
      return result;
    }});
  }
  /* media detector */
  function publish(hover) {
    if (!button) return;
    if (!main) post(upstream, {type:'hover', hover});
    else window.ipc?.postMessage(JSON.stringify({cmd:'media_hover', key:'__VENTUS_HOVER_KEY__', hover}));
  }
  // An iframe can be several open shadow roots deep. Resolve its WindowProxy
  // only for hover or selection. Merely loading a frame needs no DOM walk.
  function findFrame(root, source) {
    for (const f of root.querySelectorAll('iframe,frame')) if (f.contentWindow===source) return f;
    for (const host of root.querySelectorAll('*')) {
      if (!host.shadowRoot) continue;
      const frame=findFrame(host.shadowRoot,source);
      if (frame) return frame;
    }
  }
  function frameOf(child) {
    if (child.source.closed || children.get(child.source)!==child) return;
    const frame=child.frame ??= findFrame(document,child.source);
    if (frame?.isConnected && frame.contentWindow===child.source) return frame;
  }
  function exposed(frame,x,y) {
    for (let node=frame; node;) {
      const root=node.getRootNode();
      if (root.elementFromPoint?.(x,y)!==node) return false;
      node=root.host;
    }
    return true;
  }
  function position() {
    raf = 0;
    if (!active) return;
    const {frame, hover} = active;
    if (!frame.isConnected || document.hidden || document.fullscreenElement) {
      active = null;
      return publish(null);
    }
    const r = frame.getBoundingClientRect();
    const sx = r.width / (frame.offsetWidth || 1), sy = r.height / (frame.offsetHeight || 1);
    const x = r.left + frame.clientLeft * sx, y = r.top + frame.clientTop * sy;
    let left = Math.max(0,x + (hover.right - hover.width) * sx);
    let right = Math.min(innerWidth, x + hover.right * sx);
    let top = Math.max(0,y + hover.top * sy);
    let bottom = Math.min(innerHeight,y + (hover.top + hover.height) * sy);
    const parentOf=el=>el.parentElement || el.getRootNode().host;
    for (let el=parentOf(frame); el && el!==document.body; el=parentOf(el)) {
      const style=getComputedStyle(el);
      const box=el.getBoundingClientRect();
      if (style.overflowY !== 'visible') { top=Math.max(top,box.top); bottom=Math.min(bottom,box.bottom); }
      if (style.overflowX !== 'visible') { left=Math.max(left,box.left); right=Math.min(right,box.right); }
    }
    if (right-left<44 || bottom-top<(hover.audio?24:44) ||
        !exposed(frame,right-24,top+Math.min(20,(bottom-top)/2))) return publish(null);
    publish({...hover, top, right, width:right-left, height:bottom-top, audio_above:hover.audio_above && top>=y+30});
  }
  function schedule() {
    if (active && !raf) raf = requestAnimationFrame(position);
  }
  const resize = new ResizeObserver(schedule);
  function track(child, hover) {
    if (!hover && active?.child !== child) return;
    resize.disconnect();
    active = null;
    if (!hover) return publish(null);
    const frame = frameOf(child);
    if (!frame) return publish(null);
    route(hover.token,child);
    active = {child,frame,hover};
    resize.observe(frame);
    position();
  }
  function route(token,child) {
    if (!routes.has(token) && routes.size>=32) routes.delete(routes.keys().next().value);
    routes.set(token,child);
  }
  function disconnect(child) {
    if (active?.child===child) track(child,null);
    for (const task of pending.values()) if (task.child===child) task.done(null);
    children.delete(child.source);
    for (const [token,target] of listRoutes) if (target===child) listRoutes.delete(token);
    for (const [token,target] of routes) if (target===child) routes.delete(token);
    child.port.close();
  }
  function request(child, args, timeout) {
    if (child.source.closed || children.get(child.source)!==child) return Promise.resolve(null);
    const id=++sequence;
    return new Promise(resolve=>{
      const timer=setTimeout(()=>{pending.delete(id);resolve(null);},timeout);
      pending.set(id,{child,done:value=>{clearTimeout(timer);pending.delete(id);resolve(value);}});
      post(child.port,{type:'call',args,id});
    });
  }
  function configure(on, visible) {
    if (enabled===on && button===(on && visible)) return;
    detector?.dispose();
    for (const task of pending.values()) task.done(null);
    detector=null;
    active=null;
    resize.disconnect();
    routes.clear();
    listRoutes.clear();
    enabled=on;
    button=on && visible;
    for (const name of ['scroll','resize','fullscreenchange']) {
      if (button) addEventListener(name,schedule,{capture:true,passive:true});
      else removeEventListener(name,schedule,true);
    }
    if (enabled) detector=install(hover=>{
      if (hover) { active=null; resize.disconnect(); }
      if (!active) publish(hover);
    },button);
    for (const child of children.values()) post(child.port,{type:'settings',on,visible});
  }
  // What the last right-click could download. The frame that got the click knows it best, so nothing
  // is measured here. The first frame that knows answers, a slow one cannot hold the others up.
  function menu(inFrame) {
    const own=main && inFrame ? null : detector.clicked();
    if (own || (main && !inFrame)) return own;
    return new Promise(resolve=>{
      Promise.all([...children.values()].map(async child=>{
        const found=await request(child,[0,'menu'],200);
        if (!Array.isArray(found)) return;
        for (const {token} of found) route(token,child);
        resolve(found);
      })).then(()=>resolve(null));
    });
  }
  async function call(token,action,stem,publicOnly=false) {
    if (!enabled || !detector) return null;
    const local = main ? window.__ventusDownloadMedia : detector;
    if (action==='list') {
      for (const child of children.values()) if (child.source.closed) disconnect(child);
      const rows=await local(0,'list');
      const frames=[...children.values()];
      const groups=await Promise.all(frames.map(child=>request(child,[0,'list'],500)));
      if (!enabled || detector!==local) return [];
      // Keep the routes for exactly the returned rows. Background hover activity
      // and large image galleries must not evict the user's selected player.
      listRoutes.clear();
      const result=[];
      for (const images of [false,true]) {
        for (let i=-1;i<groups.length;i++) {
          const items=i<0 ? rows : groups[i];
          if (!Array.isArray(items)) continue;
          for (const item of items) {
            if ((item.kind==='Image')!==images) continue;
            if (i>=0 && item.token) listRoutes.set(item.token,frames[i]);
            result.push(item);
            if (result.length===300) return result;
          }
        }
      }
      return result;
    }
    if (action==='menu') return menu(stem);
    const child=listRoutes.get(token) || routes.get(token);
    if (child) {
      const frame=frameOf(child);
      if (!frame) return null;
      const sandbox=frame.hasAttribute('sandbox') && !frame.sandbox?.contains('allow-downloads');
      return request(child,[token,action,stem,publicOnly || sandbox],4000);
    }
    if (typeof action==='boolean') return local.buttonHover?.(token,action);
    return local(token,action,stem,publicOnly);
  }
  // The bootstrap runs before page scripts. Accept only ports from our own
  // document-start scripts in immediate child frames, never page commands.
  addEventListener('message',e=>{
    if (!e.isTrusted || e.data !== 'ventus:media:__VENTUS_FRAME_KEY__' || !e.ports.length) return;
    e.stopImmediatePropagation();
    const source=e.source;
    if (!source || source===window || source.parent!==window) return;
    if (children.has(source)) disconnect(children.get(source));
    if (children.size>=64) {
      for (const c of children.values()) if (c.source.closed) disconnect(c);
      if (children.size>=64) return;
    }
    const port=e.ports[0], child={source,port};
    children.set(source,child);
    port.onmessage=({data})=>{
      if (children.get(source)!==child) return;
      if (data.type==='bye') return disconnect(child);
      if (!enabled) return;
      if (data.type==='hover' && button) track(child,data.hover);
      const task=pending.get(data.id);
      if (data.type==='reply' && task?.child===child) task.done(data.value);
    };
    post(port,{type:'settings',on:enabled,visible:button});
  },true);
  if (main) {
    Object.defineProperty(window,'__ventusMediaBridge',{value:(secret,...args)=>{
      if (secret!==key) return;
      if (args[0]==='settings') return configure(args[1],args[2]);
      return call(...args);
    }});
  } else {
    const channel = new MessageChannel();
    upstream=channel.port1;
    upstream.onmessage=async ({data})=>{
      if (data.type==='settings') configure(data.on,data.visible);
      else if (data.type==='call') {
        let value=null;
        try { value=await call(...data.args); } catch {}
        post(upstream,{type:'reply',id:data.id,value});
      }
    };
    parent.postMessage('ventus:media:__VENTUS_FRAME_KEY__','*',[channel.port2]);
    addEventListener('pagehide',e=>{if (!e.persisted) post(upstream,{type:'bye'});});
  }
})();
