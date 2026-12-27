fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn popup_chrome_html(
    pip: bool,
    host: &str,
    secure: bool,
    can_return: bool,
    dark: bool,
    ask_in_private: Option<bool>,
) -> String {
    let prompt = if let Some(private) = ask_in_private {
        let always = if private {
            ""
        } else {
            r#"<button data-choice="allow">Always allow</button>"#
        };
        let block = if private { "Not now" } else { "Block" };
        format!(
            r#"<section id="ask" aria-labelledby="question">
          <strong id="question">Allow automatic picture-in-picture when you switch tabs?</strong>
          {always}<button data-choice="once">Allow this time</button>
          <button data-choice="block">{block}</button>
        </section>"#
        )
    } else {
        String::new()
    };
    let theme_attr = if dark { "" } else { " data-theme=\"light\"" };
    let body_class = if pip { " class=\"pip\"" } else { "" };
    let label = if host.is_empty() {
        if pip {
            "Picture-in-Picture"
        } else {
            "Loading…"
        }
    } else {
        host
    };
    let origin_html = escape_html(label);
    let lock_style = if secure { "var(--ok)" } else { "var(--warn)" };
    let return_btn = if pip && can_return {
        r##"<button class="act" id="ret" title="Back to tab" aria-label="Back to tab"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M19 14v5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h5"/><path d="M15 3h6v6"/><path d="M10 14L21 3"/></svg></button>"##
    } else {
        ""
    };
    format!(
        r##"<!doctype html><html{theme_attr}><head><meta charset="utf-8"><style>
:root{{--bg:#0c0a09;--bg2:#141110;--fg:#f5f5f4;--muted:#a8a29e;--line:#262220;--badge:#ffffff0a;--hover:#ffffff14;--ok:#34d399;--warn:#f59e0b;}}
html[data-theme="light"]{{--bg:#f4f2f0;--bg2:#faf9f8;--fg:#1c1917;--muted:#78716c;--line:#e7e5e4;--badge:#00000008;--hover:#0000000f;--ok:#059669;--warn:#d97706;}}
*{{margin:0;padding:0;box-sizing:border-box;}}
html,body{{height:100%;}}
body{{background:linear-gradient(180deg,var(--bg2),var(--bg));color:var(--fg);font-family:'Segoe UI',system-ui,-apple-system,sans-serif;overflow:hidden;-webkit-user-select:none;user-select:none;cursor:default;}}
.bar{{display:flex;align-items:center;height:100%;padding:0 8px 0 11px;gap:9px;border-bottom:1px solid var(--line);}}
#ask{{height:calc(100% - 32px);display:flex;flex-direction:column;justify-content:safe center;gap:6px;padding:10px 16px;overflow:auto;font-size:13px;}}
#ask strong{{font-weight:600;margin-bottom:4px;}}
#ask button{{flex:none;background:var(--badge);border:1px solid var(--line);color:var(--fg);font:inherit;border-radius:7px;padding:6px;cursor:pointer;}}
#ask button:hover{{background:var(--hover);}}
#ask button:first-of-type{{background:var(--fg);color:var(--bg);}}
body.pip .bar{{height:32px;padding:0 6px 0 9px;gap:6px;}}
.badge{{width:24px;height:24px;border-radius:7px;background:var(--badge);border:1px solid var(--line);display:flex;align-items:center;justify-content:center;flex:none;}}
body.pip .badge{{width:20px;height:20px;border-radius:5px;border:none;background:transparent;}}
.lock{{width:12px;height:12px;color:{lock_style};}}
.left{{display:flex;flex-direction:column;justify-content:center;min-width:0;flex:1;line-height:1.15;}}
.origin{{font-size:12.5px;font-weight:600;color:var(--fg);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;letter-spacing:.1px;}}
body.pip .origin{{font-size:11.5px;font-weight:500;}}
.tag{{font-size:10px;color:var(--muted);letter-spacing:.3px;}}
body.pip .tag{{display:none;}}
.act,.close{{width:28px;height:28px;border:none;background:transparent;color:var(--muted);border-radius:8px;display:flex;align-items:center;justify-content:center;cursor:pointer;flex:none;transition:background .12s,color .12s;}}
body.pip .act,body.pip .close{{width:24px;height:24px;border-radius:6px;}}
.act:hover{{background:var(--hover);color:var(--fg);}}
.close:hover{{background:#ef444420;color:#f87171;}}
.act svg,.close svg{{width:13px;height:13px;}}
body.pip .act svg,body.pip .close svg{{width:12px;height:12px;}}
</style></head><body{body_class}>
<div class="bar" id="bar">
  <div class="badge"><svg class="lock" id="lock" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/></svg></div>
  <div class="left">
    <span class="origin" id="origin">{origin_html}</span>
    <span class="tag">Opened by a site</span>
  </div>
  {return_btn}
  <button class="close" id="close" title="Close" aria-label="Close"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4"><path d="M6 6l12 12M18 6L6 18"/></svg></button>
</div>
{prompt}
<script>
const ask=document.getElementById('ask');
if(ask){{
  document.title='Automatic picture-in-picture';
  ask.addEventListener('click',e=>{{
    if(!e.target.dataset.choice)return;
    send(e.target.dataset.choice);
    ask.remove();
    document.title='';
  }});
}}
function send(cmd){{try{{window.ipc.postMessage(JSON.stringify({{cmd:cmd}}));}}catch(_){{}}}}
document.getElementById('bar').addEventListener('mousedown',function(e){{
  if(e.button!==0)return;
  if(e.target.closest('button'))return;
  send('popup_drag');
}});
var ret=document.getElementById('ret');
if(ret)ret.addEventListener('click',function(){{send('popup_return_to_tab');}});
document.getElementById('close').addEventListener('click',function(){{send('popup_close');}});
window.__popup={{
  setOrigin:function(host,secure){{
    var o=document.getElementById('origin');if(o)o.textContent=host||'';
    var l=document.getElementById('lock');if(l)l.style.color=secure?'var(--ok)':'var(--warn)';
  }},
  setTheme:function(dark){{
    if(dark)document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme','light');
  }}
}};
</script></body></html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::popup_chrome_html;

    #[test]
    fn pip_chrome_renders_origin_and_respects_can_return_and_theme() {
        let html = popup_chrome_html(true, "meet.google.com", true, true, false, None);
        assert!(html.contains(r#"<html data-theme="light">"#));
        assert!(html.contains(r#"class="pip""#));
        assert!(html.contains("meet.google.com"));
        assert!(html.contains(r#"id="ret""#));

        let no_return = popup_chrome_html(true, "a<script>", false, false, true, None);
        assert!(!no_return.contains(r#"<html data-theme="light">"#));
        assert!(!no_return.contains(r#"id="ret""#));
        assert!(no_return.contains("a&lt;script&gt;"));
    }
}
