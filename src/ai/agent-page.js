// Runs only in a private WebView2 isolated world. References belong to this document.
function agentPage(action, args, scanId, expectedUrl) {
  const stale = {stale:true, error: 'Page or control changed. Read the page and scan again.'};
  if (location.href !== expectedUrl || !document.body) return stale;
  const read = ['get_page_text','get_page_interactive_elements','check_page'].includes(action);
  if (read || action === 'click_element' || action === 'type_text') {
    const text = document.body.innerText.trim();
    const lead = text.slice(0,700);
    const password = document.querySelector?.('input[type="password"]');
    const login = password?.checkVisibility() ||
      /^(?:login required|sign in required|log in to continue|sign in to continue|silakan (?:login|masuk) untuk melanjutkan)[.!]?$/im.test(lead) ||
      (text.length < 1500 && /(?:you.re not logged in|log in to continue or head back)/i.test(lead));
    const verify = /^(?:verify (?:that )?you.re human|verify you are human|security verification|verifikasi keamanan|are you a robot)[?.!]?$/im.test(lead);
    if (login || verify) return {handoff:login ? 'login' : 'verify'};
    if (read && action !== 'get_page_interactive_elements' && (!text || /^(loading|please wait|memuat)[.…\s]*$/i.test(text))) return {loading:true};
    if (/^(?:502 bad gateway|503 service unavailable|504 gateway timeout|this site can.t be reached|access denied|page not found)$/im.test(lead) && text.length < 2000) {
      return {error:'This page is unavailable. Try another public source within the request or ask the user for help. Do not bypass access restrictions.'};
    }
    if (action === 'check_page') return {ready:true};
    if (action === 'get_page_text') return text.slice(0,16000);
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
    const text = el.getAttribute('aria-label') || el.labels?.[0]?.innerText ||
      (el.matches('input,textarea') ? el.placeholder || (el.type === 'submit' && el.value) : el.innerText) ||
      el.title || el.name || el.localName;
    return {type:el.type || el.localName, text:text.trim().slice(0,160), href:el.href || ''};
  }
  if (action === 'get_page_interactive_elements') {
    const results = [];
    globalThis.agentRefs = new Map();
    for (const el of document.querySelectorAll('a[href],button,input,select,textarea,[onclick],[role="button"],[role="link"],[role="tab"],[role="menuitem"],[tabindex="0"]')) {
      const info = describe(el);
      if (!info) continue;
      const element_id = scanId + '-' + results.length;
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
  const fingerprint = JSON.stringify([location.href,info,el.name,el.value,destination,method,fields,action,args]);
  if (scanId !== 'commit') {
    ref.review = fingerprint;
    return {label:info.text, destination, submit:!!form && ['submit','image'].includes(el.type),
      review: (typing ? 'Type into ' : 'Click ') + JSON.stringify(info.text) +
      (typing ? '\nText: ' + JSON.stringify(args.text) : '') + '\nDestination: ' + destination +
      (form ? '\nForm fields: ' + fields.filter(f => f[3] !== 'hidden').map(([name,value,checked,type]) =>
        JSON.stringify(name || type) + ' = ' + JSON.stringify(['radio','checkbox'].includes(type) ? checked : value)
      ).join(', ') : '')};
  }
  const approved = ref.review;
  delete ref.review;
  if (approved !== fingerprint) return stale;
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
  return {dispatched:true, pageChanged, instruction:'Read the resulting page to verify the outcome before reporting success. Do not repeat an uncertain action.'};
}
