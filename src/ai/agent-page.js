// Runs only in a private WebView2 isolated world. References belong to this document.
function agentPage(action, args, scanId, expectedUrl) {
  const stale = {stale:true, error: 'Page or control changed. Read the page and scan again.'};
  if (location.href !== expectedUrl || !document.body) return stale;
  const read = ['get_page_text','get_page_interactive_elements','check_page','inspect_page','read_page'].includes(action);
  const compact = s => (s || '').replace(/\s+/g,' ').trim();
  const visible = el => el.checkVisibility({opacityProperty:true,visibilityProperty:true});
  const headingSelector = 'h1,h2,h3,h4,h5,h6,[role="heading"]';
  const context = el => {
    const container = el.closest('article,section,li,tr,fieldset,[role="row"],[role="listitem"],[role="dialog"]');
    return compact(container?.getAttribute('aria-label') || container?.querySelector?.(headingSelector + ',legend,th')?.innerText ||
      container?.innerText).slice(0,180);
  };
  if (read || ['click_element','type_text','select_option'].includes(action)) {
    const text = document.body.innerText.trim();
    const lead = text.slice(0,700);
    const password = document.querySelector?.('input[type="password"]');
    const login = password?.checkVisibility() ||
      /^(?:login required|sign in required|log in to continue|sign in to continue|silakan (?:login|masuk) untuk melanjutkan)[.!]?$/im.test(lead) ||
      (text.length < 1500 && /(?:you.re not logged in|log in to continue or head back)/i.test(lead));
    const verify = /unusual traffic from your computer network|traffic yang tidak biasa|lalu lintas yang tidak biasa|complete the security check|checking your browser before accessing|verify you are (?:a )?human/i.test(lead) ||
      /^(?:verify (?:that )?you.re human|verify you are human|security verification|verifikasi keamanan|are you a robot)[?.!]?$/im.test(lead);
    if (login || verify) return {handoff:login ? 'login' : 'verify'};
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
        text:slice,offset,next_offset:offset+slice.length < source.length ? offset+slice.length : null,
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
  const sensitive = el => ['password','file','hidden'].includes(el.type) ||
    /password|one-time-code|cc-|webauthn/i.test(el.autocomplete || '');
  function describe(el) {
    if (!el.isConnected || el.matches(':disabled') || sensitive(el) ||
        el.closest('[inert],[aria-disabled="true"]') ||
        !el.checkVisibility({opacityProperty:true,visibilityProperty:true})) return null;
    const box = el.getBoundingClientRect();
    const x = (Math.max(0, box.left) + Math.min(innerWidth, box.right)) / 2;
    const y = (Math.max(0, box.top) + Math.min(innerHeight, box.bottom)) / 2;
    if (!box.width || !box.height || !el.contains(document.elementFromPoint(x,y))) return null;
    const labelled = el.getAttribute('aria-labelledby')?.split(/\s+/)
      .map(id => document.getElementById(id)?.innerText).join(' ');
    const text = el.getAttribute('aria-label') || labelled || el.labels?.[0]?.innerText ||
      (el.matches('input,textarea') ? el.placeholder || (el.type === 'submit' && el.value) : el.innerText) ||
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
  if (action === 'get_page_interactive_elements') {
    const results = [];
    const prior = new Map();
    for (const [id, entry] of globalThis.agentRefs || []) prior.set(entry.el,{id,info:entry.info});
    globalThis.agentRefs = new Map();
    for (const el of document.querySelectorAll('a[href],button,input,select,textarea,summary,[role="checkbox"],[role="switch"],[role="radio"],[onclick],[role="button"],[role="link"],[role="tab"],[role="menuitem"],[tabindex="0"]')) {
      const info = describe(el);
      if (!info) continue;
      const previous = prior.get(el);
      const element_id = previous && JSON.stringify(previous.info) === JSON.stringify(info)
        ? previous.id : scanId + '-' + results.length;
      agentRefs.set(element_id, {el, info});
      results.push({element_id,...info});
      if (results.length === 150) break;
    }
    if (!results.length && !document.body.innerText.trim()) return {loading:true};
    return results;
  }
  const ref = globalThis.agentRefs?.get(args.element_id);
  if (!ref || JSON.stringify(describe(ref.el)) !== JSON.stringify(ref.info)) return stale;
  const {el, info} = ref;
  const typing = action === 'type_text';
  const selecting = action === 'select_option';
  const options = selecting && el.type === 'select-one' ? Array.from(el.options).filter(o =>
    o.label === args.label && !o.matches(':disabled')) : [];
  if (selecting && options.length !== 1) return {error:'Choose one unique enabled option by its exact label.'};
  if (typing && (!el.matches('input,textarea') || el.readOnly ||
      !['text','search','url','email','tel','textarea','number'].includes(el.type) ||
      typeof args.text !== 'string')) return {error:'Choose an editable, non-sensitive text field.'};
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
