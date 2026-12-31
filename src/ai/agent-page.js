// Runs only in a private WebView2 isolated world. References belong to this document.
function agentPage(action, args, scanId, expectedUrl) {
  const stale = {stale:true, error: 'Page or control changed. Read the page and scan again.'};
  if (location.href !== expectedUrl || !document.body) return stale;
  const read = ['get_page_text','get_page_interactive_elements','check_page','inspect_page','read_page','find_elements','view','get_page_html','list_requests'].includes(action);
  const pointing = ['mouse','press_key'].includes(action);
  const compact = s => (s || '').replace(/\s+/g,' ').trim();
  const visible = el => el.checkVisibility({opacityProperty:true,visibilityProperty:true});
  const sensitive = el => ['password','file','hidden'].includes(el.type) ||
    /password|one-time-code|cc-|webauthn/i.test(el.autocomplete || '');
  // Web components keep their controls in shadow roots, which a plain query cannot see.
  const everywhere = (selector, root = document) => [...root.querySelectorAll(selector),
    ...[...root.querySelectorAll('*')].flatMap(el => el.shadowRoot ? everywhere(selector, el.shadowRoot) : [])];
  const headingSelector = 'h1,h2,h3,h4,h5,h6,[role="heading"]';
  const context = el => {
    const container = el.closest('article,section,li,tr,fieldset,[role="row"],[role="listitem"],[role="dialog"]');
    return compact(container?.getAttribute('aria-label') || container?.querySelector?.(headingSelector + ',legend,th')?.innerText ||
      container?.innerText).slice(0,180);
  };
  // Names that sites give to secrets, in attributes, form fields, meta tags and addresses.
  const secret = /nonce|token|csrf|xsrf|secret|api.?key|auth|session|passw|signature|credential/i;
  const cleanUrl = value => {
    try {
      const url = new URL(value, location.href);
      for (const key of [...url.searchParams.keys()]) if (secret.test(key) || /^(code|key|sig)$/i.test(key)) url.searchParams.set(key,'hidden');
      url.username = url.password = '';
      return url.href.slice(0,500);
    } catch { return ''; }
  };
  if (action === 'cursor') {
    // The AI app's own pointer. It is only a picture: it never gets clicks and is not part of the page text.
    const el = args.element_id ? globalThis.agentRefs?.get(args.element_id)?.el : document.activeElement;
    let {x,y} = args;
    if (x == null && el && el !== document.body) {
      const box = el.getBoundingClientRect();
      x = (Math.max(0,box.left) + Math.min(innerWidth,box.right)) / 2;
      y = (Math.max(0,box.top) + Math.min(innerHeight,box.bottom)) / 2;
    }
    if (x == null) return {ready:true};
    let host = globalThis.agentCursor;
    if (!host?.isConnected) {
      host = globalThis.agentCursor = document.createElement('div');
      host.popover = 'manual';
      host.setAttribute('aria-hidden','true');
      host.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:0;height:0;overflow:visible;display:block;' +
        'pointer-events:none;z-index:2147483647;transform:translate(' + innerWidth/2 + 'px,' + innerHeight + 'px)' +
        (matchMedia('(prefers-reduced-motion:reduce)').matches ? '' : ';transition:transform .24s cubic-bezier(.2,.8,.2,1)');
      const arrow = document.createElementNS('http://www.w3.org/2000/svg','svg');
      arrow.setAttribute('viewBox','0 0 24 24');
      arrow.style.cssText = 'position:absolute;left:-3px;top:-2px;width:26px;height:26px;transform-origin:3px 2px;filter:drop-shadow(0 2px 4px #0006)';
      const shape = document.createElementNS('http://www.w3.org/2000/svg','path');
      shape.setAttribute('d','M3 2l6.5 18 3-7.5L20 9.500z');
      shape.style.cssText = 'fill:#6d5efc;stroke:#fff;stroke-width:1.6;stroke-linejoin:round';
      arrow.append(shape);
      const name = document.createElement('div');
      name.style.cssText = 'position:absolute;left:17px;top:19px;padding:2px 8px;border-radius:9px;background:#6d5efc;color:#fff;' +
        'font:600 11px/16px system-ui,sans-serif;white-space:nowrap;box-shadow:0 2px 6px #0004';
      name.textContent = args.name;
      const root = host.attachShadow({mode:'closed'});
      root.append(arrow,name);
      host.press = () => arrow.animate([{transform:'scale(1)'},{transform:'scale(.75)'},{transform:'scale(1)'}],{duration:220,delay:200});
      document.documentElement.append(host);
      host.getBoundingClientRect();
    }
    // Shown again each time, so that it stays above a dialog the page opened meanwhile.
    try { host.hidePopover(); host.showPopover(); } catch {}
    host.style.transform = 'translate(' + x + 'px,' + y + 'px)';
    if (args.press) host.press();
    clearTimeout(globalThis.agentCursorTimer);
    globalThis.agentCursorTimer = setTimeout(() => host.remove(), 15000);
    return {ready:true};
  }
  if (read || pointing || ['click_element','type_text','select_option'].includes(action)) {
    const text = document.body.innerText.trim();
    const lead = text.slice(0,700);
    const password = document.querySelector?.('input[type="password"]');
    const login = password?.checkVisibility() ||
      /^(?:login required|sign in required|log in to continue|sign in to continue|silakan (?:login|masuk) untuk melanjutkan)[.!]?$/im.test(lead) ||
      (text.length < 1500 && /(?:you.re not logged in|log in to continue or head back)/i.test(lead));
    const verify = /unusual traffic from your computer network|traffic yang tidak biasa|lalu lintas yang tidak biasa|complete the security check|checking your browser before accessing|verify you are (?:a )?human/i.test(lead) ||
      /^(?:verify (?:that )?you.re human|verify you are human|security verification|verifikasi keamanan|are you a robot)[?.!]?$/im.test(lead);
    if (login || verify) return {handoff:login ? 'login' : 'verify'};
    if (action === 'view' && everywhere('input,select,textarea').some(f => !['hidden','file','password'].includes(f.type) &&
        sensitive(f) && f.value && visible(f))) {
      return {error:'A card number or code is visible on this page, so no picture was taken. Ask the user to finish this part.'};
    }
    if (action === 'list_requests') {
      const want = compact(args.query).toLowerCase();
      return performance.getEntriesByType('navigation').concat(performance.getEntriesByType('resource'))
        .map(r => ({url:cleanUrl(r.name), type:r.initiatorType, status:r.responseStatus || null, ms:Math.round(r.duration), bytes:r.transferSize}))
        .filter(r => !want || (r.url + ' ' + r.type + ' ' + r.status).toLowerCase().includes(want)).slice(-150);
    }
    if (action === 'get_page_html') {
      let root = document.documentElement;
      if (args.element_id) root = globalThis.agentRefs?.get(args.element_id)?.el;
      else if (args.selector) try { root = document.querySelector(args.selector); } catch { return {error:'This is not a valid CSS selector.'}; }
      if (!root?.isConnected) return {error:'Nothing on the page matches.'};
      // A copy in a document that never runs scripts or loads anything.
      const copy = document.implementation.createHTMLDocument('').importNode(root, true);
      for (const el of [copy, ...copy.querySelectorAll('*')]) {
        if (['script','noscript','template'].includes(el.localName) && el.innerHTML) el.textContent = '…';
        const hidden = sensitive(el) || secret.test([el.name,el.id,el.getAttribute('name'),el.getAttribute('property')].join(' '));
        if (hidden && el.localName === 'textarea') el.textContent = '';
        for (const {name,value} of [...el.attributes]) {
          if (secret.test(name) || name === 'srcdoc' || (hidden && ['value','content'].includes(name))) el.setAttribute(name,'hidden');
          else if (['href','src','action','formaction','poster','data'].includes(name) && /[?@]/.test(value) && !/^(data|javascript|mailto):/i.test(value)) el.setAttribute(name,cleanUrl(value));
          else if (value.length > 400) el.setAttribute(name,value.slice(0,400) + '…');
        }
      }
      const comments = document.createTreeWalker(copy, NodeFilter.SHOW_COMMENT);
      const gone = [];
      while (comments.nextNode()) gone.push(comments.currentNode);
      gone.forEach(node => node.remove());
      const html = copy.outerHTML.replace(/\n\s*\n+/g,'\n');
      const offset = Math.max(0, Number(args.offset) || 0);
      return {url:cleanUrl(location.href), html:html.slice(offset,offset+20000), offset,
        next_offset:offset+20000 < html.length ? offset+20000 : null};
    }
    if (action === 'view') return {url:location.href, width:innerWidth, height:innerHeight, ratio:devicePixelRatio, x:scrollX, y:scrollY};
    if (read && action !== 'get_page_interactive_elements' && (!text || /^(loading|please wait|memuat)[.…\s]*$/i.test(text))) return {loading:true};
    if (/^(?:502 bad gateway|503 service unavailable|504 gateway timeout|this site can.t be reached|access denied|page not found|halaman tidak tersedia|halaman tidak ditemukan)$/im.test(lead) && text.length < 2000) {
      return {error:'This page is unavailable. Try another public source within the request or ask the user for help. Do not bypass access restrictions.'};
    }
    if (action === 'inspect_page' || action === 'read_page') {
      const main = document.querySelector('main,[role="main"]');
      const content = main && visible(main) ? main.innerText.trim() || text : text;
      const headings = [];
      for (const h of document.querySelectorAll(headingSelector)) {
        if (!visible(h)) continue;
        const label = compact(h.innerText).slice(0,160);
        if (label) headings.push({level:h.getAttribute('aria-level') || h.localName, label});
        if (headings.length === 24) break;
      }
      const links = new Map();
      for (const a of document.querySelectorAll('a[href]')) {
        if (links.size >= 400) break;
        if (!visible(a)) continue;
        let url;
        try { url = new URL(a.href); } catch { continue; }
        if (!/^https?:$/.test(url.protocol) || url.username || url.password ||
            url.href.length > 2048 || url.href === location.href) continue;
        const heading = a.querySelector(headingSelector);
        const label = compact(heading?.innerText || a.innerText || a.getAttribute('aria-label') ||
          a.querySelector('img')?.alt).slice(0,180);
        if (!label) continue;
        const box = a.getBoundingClientRect();
        const score = 5*!!heading + 3*!!main?.contains(a) + 2*(box.bottom>0 && box.top<innerHeight) +
          (label.length > 20) - 6*!!a.closest('nav,header,footer,[role="navigation"]');
        if ((links.get(url.href)?.score ?? -Infinity) < score) links.set(url.href,{a,label,url:url.href,score});
      }
      const ranked = [...links.values()].sort((a,b) => b.score-a.score).slice(0,14)
        .map(({a,label,url}) => ({label,url,context:context(a)}));
      const detailed = action === 'read_page';
      const source = detailed ? text : content;
      let offset = detailed ? Math.max(0, Number(args?.offset) || 0) : 0;
      const query = detailed && typeof args?.find === 'string' ? args.find.trim() : '';
      if (query) {
        const index = source.toLowerCase().indexOf(query.toLowerCase(), offset);
        if (index < 0) return {url:location.href, no_match:true, error:'No matching rendered text at this offset. Try a different phrase or read the page.'};
        offset = Math.max(0,index-350);
      }
      const limit = detailed ? (query ? 2200 : 12000) : 3200;
      const slice = source.slice(offset,offset+limit);
      return {url:location.href,title:document.title.slice(0,240),headings,
        text:slice,...(args?.full && {full:content.slice(0,40000)}),offset,next_offset:offset+slice.length < source.length ? offset+slice.length : null,
        links:ranked, frames:document.querySelectorAll('iframe').length};
    }
    if (action === 'check_page') return {ready:true};
    if (action === 'get_page_text') return readText();
    function readText() {
      if (globalThis.scrollY > 0 && text.length > 16000) {
        const visible = [];
        const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
        let node;
        while ((node = walker.nextNode()) && visible.length < 500) {
          if (!node.textContent.trim() || !node.parentElement?.checkVisibility({visibilityProperty:true})) continue;
          const range = document.createRange();
          range.selectNodeContents(node);
          const box = range.getBoundingClientRect();
          if (box.height && box.bottom > 0 && box.top < innerHeight) visible.push(node.textContent.trim());
        }
        if (visible.length) return visible.join('\n').slice(0,16000);
      }
      return text.slice(0,16000);
    }
  }
  if (action === 'scroll_page') {
    const amount = Math.min(3000, Math.max(1, Number(args.amount) || 400));
    if (args.direction === 'top') window.scrollTo(0, 0);
    else if (args.direction === 'bottom') window.scrollTo(0, document.body.scrollHeight);
    else window.scrollBy(0, args.direction === 'up' ? -amount : amount);
    return {scrollY};
  }
  const guarded = form => [...(form?.elements || [])].some(field =>
    !field.disabled && field.matches('input,select,textarea') && sensitive(field) && field.type !== 'hidden' && field.value);
  if (action === 'upload_file') {
    const near = args.element_id && globalThis.agentRefs?.get(args.element_id)?.el;
    if (args.element_id && !near?.isConnected) return stale;
    const inputs = everywhere('input[type="file"]').filter(f => !f.disabled);
    const input = near ? [near, near.control, near.querySelector('input[type="file"]'),
      near.closest('form,section,[role="dialog"]')?.querySelector('input[type="file"]')].find(f => f?.type === 'file') :
      inputs.length === 1 && inputs[0];
    if (!input) return {error:inputs.length ? 'There are several file fields. Give the element_id of the button next to the right one.' :
      'There is no file field on this page yet. Open the upload dialog first.'};
    if (scanId === 'commit') return globalThis.agentFile === input ? {ready:true} : stale;
    globalThis.agentFile = input;
    const destination = input.form?.action || '';
    return {label:compact(input.labels?.[0]?.innerText || input.getAttribute('aria-label') || input.name).slice(0,120), destination,
      review:'Upload ' + args.path + (destination ? '\nDestination: ' + destination : '')};
  }
  if (pointing) {
    let el;
    if (action === 'mouse') {
      if (Math.abs(innerWidth - args.width) > 1) return {error:'The page changed size. Take a new screenshot.'};
      for (const [x,y] of [[args.x,args.y],[args.to_x,args.to_y]]) {
        if (!(x >= 0 && y >= 0 && x < innerWidth && y < innerHeight)) return {error:'Choose a point inside the screenshot.'};
      }
      for (let root = document; root; root = el?.shadowRoot) {
        const inner = root.elementFromPoint(args.x,args.y);
        if (!inner || inner === el) break;
        el = inner;
      }
    } else {
      el = args.element_id ? globalThis.agentRefs?.get(args.element_id)?.el : document.activeElement || document.body;
      while (!args.element_id && el.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
    }
    if (!el?.isConnected) return stale;
    if (args.typing && el === document.body) return {error:'Nothing is ready for typing. Click the place first.'};
    const control = el.closest('a,button,input,select,textarea,label,[role],[onclick],[contenteditable]') || el;
    if ([el,control,control.control].some(e => e && sensitive(e)) || guarded(control.form || control.closest('form'))) {
      return {error:'This involves sensitive information. Ask the user to do it manually.'};
    }
    let frame = '';
    if (el.localName === 'iframe') { try { frame = new URL(el.src).host || 'this page'; } catch { frame = 'this page'; } }
    const label = compact(control.getAttribute('aria-label') || control.placeholder || (control.isContentEditable ? '' : control.innerText) ||
      control.title || control.name).slice(0,120);
    const mark = JSON.stringify([location.href,action,args,scrollX,scrollY,label,frame,control.localName,control.href]);
    if (scanId !== 'commit') {
      globalThis.agentPoint = mark;
      return {label, frame, destination:control.href || '', review:args.name + (args.times > 1 ? ' × ' + args.times : '') +
        (action === 'mouse' ? ' at ' + Math.round(args.x) + ', ' + Math.round(args.y) : '') +
        '\nOn: ' + JSON.stringify(label || control.localName) + (frame ? '\nInside: ' + frame : '') +
        (control.href ? '\nDestination: ' + control.href : '')};
    }
    const same = globalThis.agentPoint === mark;
    delete globalThis.agentPoint;
    if (!same) return stale;
    if (action === 'press_key' && args.element_id) el.focus?.();
    if (args.name === 'right_click') {
      // The site's own menu still opens. The one of Ventus is for the user, so it stays shut.
      // ponytail: it does open on a site that stops the event without preventing it.
      const quiet = e => e.preventDefault();
      addEventListener('contextmenu', quiet);
      setTimeout(() => removeEventListener('contextmenu', quiet), 1000);
    }
    return {ready:true};
  }
  function describe(el) {
    if (!el.isConnected || el.matches(':disabled') || sensitive(el) ||
        el.closest('[inert],[aria-disabled="true"]') ||
        !el.checkVisibility({opacityProperty:true,visibilityProperty:true})) return null;
    const box = el.getBoundingClientRect();
    const x = (Math.max(0, box.left) + Math.min(innerWidth, box.right)) / 2;
    const y = (Math.max(0, box.top) + Math.min(innerHeight, box.bottom)) / 2;
    if (!box.width || !box.height || !el.contains((el.getRootNode?.() || document).elementFromPoint(x,y))) return null;
    const labelled = el.getAttribute('aria-labelledby')?.split(/\s+/)
      .map(id => document.getElementById(id)?.innerText).join(' ');
    const text = el.getAttribute('aria-label') || labelled || el.labels?.[0]?.innerText ||
      (el.isContentEditable && el.matches('[contenteditable]') ? el.getAttribute('aria-placeholder') || el.dataset.placeholder || 'Text editor' :
        el.matches('input,textarea') ? el.placeholder || (el.type === 'submit' && el.value) : el.innerText) ||
      el.title || el.name || el.localName;
    const info = {type:el.type || el.localName, text:compact(text).slice(0,160), href:el.href || '',
      role:el.getAttribute('role') || el.localName, context:context(el)};
    for (const key of ['expanded','checked','selected','pressed','invalid']) {
      const state = el.getAttribute('aria-'+key);
      if (state != null) info[key] = state;
    }
    if (['radio','checkbox'].includes(el.type)) info.checked = el.checked;
    if (el.type === 'select-one') {
      info.options = Array.from(el.options).slice(0,80).map(o => ({label:o.label.slice(0,120),selected:o.selected,disabled:o.disabled}));
    }
    return info;
  }
  if (action === 'get_page_interactive_elements' || action === 'find_elements') {
    const controls = 'a[href],button,input,select,textarea,summary,[role="checkbox"],[role="switch"],[role="radio"],[onclick],[role="button"],[role="link"],[role="tab"],[role="menuitem"],[role="menuitemcheckbox"],[role="menuitemradio"],[role="option"],[role="combobox"],[role="treeitem"],[role="textbox"],[contenteditable]:not([contenteditable="false"]),[tabindex="0"]';
    let found = everywhere(controls);
    const finding = action === 'find_elements';
    if (finding) {
      const words = args.query.toLowerCase().split(/\s+/).filter(Boolean);
      const score = el => {
        const own = compact([el.getAttribute('aria-label'),el.labels?.[0]?.innerText,el.placeholder,el.innerText,
          el.type === 'submit' ? el.value : '',el.title,el.name].filter(Boolean).join(' ')).toLowerCase().slice(0,400);
        const hits = words.filter(w => own.includes(w)).length;
        return hits === words.length ? 2 + 1/(1+own.length) : words.every(w => own.includes(w) || context(el).toLowerCase().includes(w)) ? 1 : 0;
      };
      found = found.filter(visible).map(el => [score(el),el]).filter(([s]) => s).sort((a,b) => b[0]-a[0]).map(([,el]) => el);
      if (!found.length) return {no_match:true, error:'No control with these words. Try other words, or read the page.'};
      found[0].scrollIntoView({block:'center',behavior:'instant'});
    }
    const results = [];
    const prior = new Map();
    for (const [id, entry] of globalThis.agentRefs || []) prior.set(entry.el,{id,info:entry.info});
    if (!finding || !globalThis.agentRefs) globalThis.agentRefs = new Map();
    for (const el of found) {
      const info = describe(el);
      if (!info) continue;
      const previous = prior.get(el);
      const element_id = previous && JSON.stringify(previous.info) === JSON.stringify(info)
        ? previous.id : scanId + '-' + results.length;
      agentRefs.set(element_id, {el, info});
      results.push({element_id,...info});
      if (results.length === (finding ? 20 : 150)) break;
    }
    if (finding && !results.length) return {error:'The control exists but is covered or off screen. Close what covers it, or take a screenshot.'};
    if (!results.length && !document.body.innerText.trim()) return {loading:true};
    return results;
  }
  const ref = globalThis.agentRefs?.get(args.element_id);
  const place = ref?.el.getBoundingClientRect?.();
  if (place && (place.bottom <= 0 || place.top >= innerHeight)) ref.el.scrollIntoView?.({block:'center',behavior:'instant'});
  if (!ref || JSON.stringify(describe(ref.el)) !== JSON.stringify(ref.info)) return stale;
  const {el, info} = ref;
  const typing = action === 'type_text';
  const selecting = action === 'select_option';
  const options = selecting && el.type === 'select-one' ? Array.from(el.options).filter(o =>
    o.label === args.label && !o.matches(':disabled')) : [];
  if (selecting && options.length !== 1) return {error:'Choose one unique enabled option by its exact label.'};
  const editor = typing && el.isContentEditable === true;
  if (typing && (typeof args.text !== 'string' || !(editor || (el.matches('input,textarea') && !el.readOnly &&
      ['text','search','url','email','tel','textarea','number','date','time','datetime-local','month','week'].includes(el.type))))) return {error:'Choose an editable, non-sensitive text field.'};
  const fields = [];
  const form = el.form || el.closest('form');
  for (const field of form?.elements || []) {
    if (field.disabled || !field.matches('input,select,textarea')) continue;
    if (sensitive(field) && field.type !== 'hidden' && field.value) {
      return {error:'This form contains sensitive information. Ask the user to finish it manually.'};
    }
    const value = field.multiple && field.selectedOptions
      ? Array.from(field.selectedOptions, option => option.value) : field.value;
    fields.push([field.name,value,field.checked,field.type]);
  }
  const destination = el.href || (form && (el.hasAttribute('formaction') ? el.formAction : form.action)) || location.href;
  if (!/^https?:\/\//i.test(destination)) return {error:'Only web destinations are supported.'};
  const method = el.hasAttribute('formmethod') ? el.formMethod : form?.method;
  const fingerprint = JSON.stringify([location.href,info,el.name,el.value,destination,method,fields,action,args,options[0]?.value]);
  if (scanId !== 'commit') {
    ref.review = fingerprint;
    const main = document.querySelector?.('main,[role="main"]');
    const baseline = (main && visible(main) ? main.innerText.trim() || document.body.innerText.trim() : document.body.innerText.trim()).slice(0,3200);
    return {baseline,label:info.text, destination, submit:!!form && ['submit','image'].includes(el.type),
      review: (selecting ? 'Select ' + JSON.stringify(args.label) + ' in ' : typing ? 'Type into ' : 'Click ') + JSON.stringify(info.text) +
      (info.context ? '\nContext: ' + JSON.stringify(info.context) : '') +
      (typing ? '\nText: ' + JSON.stringify(args.text) : '') + '\nDestination: ' + destination +
      (form ? '\nForm fields: ' + fields.filter(f => f[3] !== 'hidden').map(([name,value,checked,type]) =>
        JSON.stringify(name || type) + ' = ' + JSON.stringify(['radio','checkbox'].includes(type) ? checked : value)
      ).join(', ') : '')};
  }
  const approved = ref.review;
  delete ref.review;
  if (approved !== fingerprint) return stale;
  if (selecting) {
    el.selectedIndex = options[0].index;
    el.dispatchEvent(new Event('input',{bubbles:true}));
    el.dispatchEvent(new Event('change',{bubbles:true}));
    return el.isConnected && options[0].selected ? {verified:true,selected:options[0].label} :
      {error:'Selection changed. Inspect the page before retrying.'};
  }
  if (editor) {
    // Added after what is already there, so a draft or signature is never wiped.
    el.focus();
    const range = document.createRange();
    range.selectNodeContents(el);
    range.collapse(false);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    document.execCommand('insertText', false, args.text);
    return compact(el.innerText).includes(compact(args.text)) ? {verified:true} : {error:'The editor changed the text. Check the page before retrying.'};
  }
  if (typing) {
    const proto = el.matches('textarea') ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto,'value').set.call(el,args.text);
    el.dispatchEvent(new Event('input',{bubbles:true}));
    el.dispatchEvent(new Event('change',{bubbles:true}));
    return el.isConnected && el.value === args.text ? {verified:true} : {error:'Field changed. Check the page before retrying.'};
  }
  const before = document.body.innerText.slice(0,16000);
  el.click();
  const pageChanged = location.href !== expectedUrl || before !== document.body.innerText.slice(0,16000);
  return {dispatched:true, pageChanged,controlChanged:JSON.stringify(info)!==JSON.stringify(describe(el)), instruction:'Read the resulting page to verify the outcome before reporting success. Do not repeat an uncertain action.'};
}
