"""Debug WebView2 media tests. Public pages are opt-in. Requires Playwright, yt-dlp, ffmpeg and rustc."""

import json
import re
import os
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from playwright.sync_api import sync_playwright

EXE = Path(
    os.environ.get(
        "VENTUS_TEST_EXE",
        Path(__file__).resolve().parents[1] / "target/debug/ventus.exe",
    )
)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/":
            mime = "text/html"
            data = f"""<title>Ventus media fixture</title>
                <style>body{{margin:50px}}video,audio{{display:block;margin:36px 0}}</style>
                <video controls width="420" height="210" src="/sample.webm?x=1&y=2"></video>
                <audio controls src="{self.server.cdn}/tone.wav?token=temporary"></audio>
                <audio controls controlslist="nodownload" src="/restricted.wav"></audio>""".encode()
        elif path == "/embed":
            mime = "text/html"
            data = f'<style>body{{margin:0}}</style><iframe width=450 height=235 src="{self.server.nested}/inner"></iframe>'.encode()
        elif path == "/inner":
            mime = "text/html"
            data = b'<style>body{margin:0}</style><video width=420 height=210 src="/no-extension" controls></video>'
        elif path == "/no-extension":
            mime, data = "video/webm", self.server.other
        elif path == "/post":
            mime = "text/html"
            data = b'<title>Public fixture</title><video controls src="/public.webm"></video>'
        elif path.endswith(".webm"):
            mime, data = "video/webm", self.server.video
        elif path in self.server.stream:
            mime = (
                "video/mp2t"
                if path.endswith(".ts")
                else "application/vnd.apple.mpegurl"
            )
            data = self.server.stream[path]
        elif path == "/tile.png":
            mime, data = "image/png", self.server.image
        else:
            mime, data = "audio/wav", self.server.audio
        self.send_response(200)
        self.send_header("Content-Type", mime)
        if path == "/no-extension":
            self.send_header("Content-Disposition", 'inline; filename="unrelated.webm"')
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def ffprobe(path, *args):
    return json.loads(
        subprocess.check_output(
            ["ffprobe", "-v", "error", *args, "-of", "json", str(path)]
        )
    )


def exercise(chrome, root, origin, server, receiver):
    chrome.set_default_timeout(15000)
    chrome.wait_for_function("window.__neura && state.settings?.downloads")
    chrome.evaluate("url=>send('Navigate',{url})", origin)
    for _ in range(300):
        content = next(
            (p for p in chrome.context.pages if p.url.startswith(origin)), None
        )
        if content:
            break
        chrome.wait_for_timeout(100)
    assert content, "Media fixture did not open"
    content.wait_for_function(
        "Array.from(document.querySelectorAll('video,audio')).filter(m=>m.readyState>=1).length===3"
    )
    video = content.locator("video")
    content.wait_for_function("typeof window.__ventusDownloadMedia==='function'")
    audio = content.locator("audio").first
    button = chrome.locator("#media-download")
    preparing = chrome.locator("#media-preparing")

    def hover(player):
        content.mouse.move(10, 10)
        chrome.mouse.move(10, 10)
        button.wait_for(state="hidden")
        player.hover()
        button.wait_for()
        box = button.bounding_box()
        assert abs(box["width"] - 28) < 0.1 and abs(box["height"] - 28) < 0.1, box
        assert button.evaluate("b=>getComputedStyle(b).borderRadius") == "14px"

    def completed(suffix, timeout=15000):
        path = chrome.wait_for_function(
            """([ext,seen])=>state.downloads.find(d=>d.status==='complete' &&
                d.filename.endsWith(ext) && !seen.includes(d.local_path))?.local_path""",
            arg=[suffix, list(saved_paths)],
            timeout=timeout,
        ).json_value()
        saved_paths.add(path)
        assert re.fullmatch(
            r"127\.0\.0\.1_\d{4}-\d\d-\d\d_\d\d-\d\d-\d\d(?: \(\d+\))?"
            + re.escape(suffix),
            Path(path).name,
        ), path
        return Path(path)

    saved_paths = set()

    def save(player, name, data):
        hover(player)
        button.click()
        path = completed(Path(name).suffix)
        assert path.read_bytes() == data
        preparing.wait_for(state="hidden")
        assert content.url == origin
        chrome.evaluate("closeDownloadPanel()")
        print(name, "saved intact", flush=True)
        return path

    content.mouse.move(10, 10)
    content.evaluate("""() => {
        window.lookups={hits:0,resources:0};
        const hit = document.elementsFromPoint.bind(document);
        document.elementsFromPoint=(...args)=>{lookups.hits++;return hit(...args)};
        const entries=performance.getEntriesByType.bind(performance);
        performance.getEntriesByType=(type,...args)=>{
            if(type==='resource') lookups.resources++;
            return entries(type,...args);
        };
    }""")
    content.mouse.move(310, 10, steps=48)
    chrome.wait_for_timeout(150)
    counts = content.evaluate("lookups")
    assert counts["resources"] == 0 and 0 < counts["hits"] < 48, counts
    print("48 background moves", counts, flush=True)
    content.evaluate(
        "document.querySelector('video').dispatchEvent(new Event('playing'))"
    )
    chrome.wait_for_timeout(250)
    assert not button.is_visible()
    hover(video)
    content.evaluate("document.dispatchEvent(new Event('visibilitychange'))")
    chrome.wait_for_timeout(200)
    assert button.is_visible()
    content.mouse.move(10, 10)
    button.wait_for(state="hidden")
    content.evaluate(
        "document.querySelector('video').dispatchEvent(new Event('playing'))"
    )
    chrome.wait_for_timeout(250)
    assert not button.is_visible()
    chrome.emulate_media(reduced_motion="no-preference")
    hover(video)
    original_box = button.bounding_box()
    face = button.locator(".media-face")
    assert face.evaluate("el=>getComputedStyle(el).animationName") == "media-arrive"
    button.hover()
    content.evaluate("document.dispatchEvent(new PointerEvent('pointerleave'))")
    assert (
        button.locator("path").first.evaluate("el=>getComputedStyle(el).animationName")
        == "media-arrow"
    )
    chrome.wait_for_timeout(420)
    assert button.is_visible()
    assert button.bounding_box() == original_box
    assert button.evaluate("b=>b.getAnimations({subtree:true}).length") == 0
    print("Animation settled without moving the hit target", flush=True)
    chrome.mouse.move(10, 10)
    button.wait_for(state="hidden")
    print("Hover only and handoff to the circle passed", flush=True)
    # Both native browser fullscreen and the site's player fullscreen can
    # start while the circle still owns a clickable region in the chrome.
    for player_fullscreen in (True, False):
        hover(video)
        if player_fullscreen:
            video.evaluate("v=>v.requestFullscreen()")
        else:
            chrome.evaluate("send('ToggleFullscreen')")
        chrome.wait_for_function(
            "document.body.classList.contains('content-fullscreen')"
        )
        button.wait_for(state="hidden")
        content.mouse.move(180, 150)
        content.mouse.move(235, 170)
        chrome.wait_for_timeout(300)
        assert chrome.evaluate("""!mediaCandidate && mediaButton.hidden &&
            _chromeOverlayCache['media-download'] === '0'""")
        if player_fullscreen:
            content.evaluate("document.exitFullscreen()")
        else:
            chrome.evaluate("send('ToggleFullscreen')")
        chrome.wait_for_function(
            "!document.body.classList.contains('content-fullscreen')"
        )
        content.wait_for_function(
            "!window.__neuraContentFullscreen && !document.fullscreenElement"
        )
        hover(video)
        assert button.bounding_box() == original_box
        content.mouse.move(10, 10)
        button.wait_for(state="hidden")
    print(
        "Player and browser fullscreen cleared the overlay and restored hover",
        flush=True,
    )
    # A sticky header can cover the video even though the video is still in
    # elementsFromPoint. The button must use the visible part of the player.
    content.evaluate("""() => {
        const bar = document.createElement('header');
        bar.id='pinned';
        bar.style='position:fixed;inset:0 0 auto;height:63px;background:#222;z-index:5';
        bar.innerHTML='<div style="height:100%">Pinned navigation</div>';
        document.body.append(bar);
        document.body.style.height='2000px';
        scrollTo(0,80);
    }""")
    content.mouse.move(150, 108)
    button.wait_for()
    area = chrome.locator("#content-area").bounding_box()

    def check_top(top):
        chrome.wait_for_function(
            "y=>Math.abs(document.querySelector('#media-download').getBoundingClientRect().top-y)<1",
            arg=area["y"] + top + 12,
            timeout=3500,
        )

    check_top(63)
    content.mouse.move(150, 35)
    button.wait_for(state="hidden")
    content.mouse.move(150, 108)
    button.wait_for()
    content.evaluate("scrollBy(0,25)")
    check_top(63)
    content.evaluate("document.querySelector('video').width=340")
    chrome.wait_for_function(
        "x=>Math.abs(document.querySelector('#media-download').getBoundingClientRect().right-x)<1",
        arg=area["x"] + 50 + 340 - 12,
        timeout=3500,
    )
    content.evaluate("scrollTo(0,175)")
    button.wait_for(state="hidden")
    content.evaluate("""() => {
        scrollTo(0,0);
        document.body.style.height='';
        document.getElementById('pinned').remove();
        document.querySelector('video').width=420;
    }""")
    print("Fixed header, scroll clipping and resize passed", flush=True)

    # The content WebView moves independently of the full-window chrome.
    # Keep the pointer still throughout the layout and zoom changes.
    def check_corner(right, top, zoom=1, left=0):
        chrome.wait_for_function(
            """([right,top]) => {
                const b = document.querySelector('#media-download').getBoundingClientRect();
                return Math.abs(b.right-right)<1 && Math.abs(b.top-top)<1;
            }""",
            arg=[area["x"] + left + right * zoom - 12, area["y"] + top * zoom + 12],
            timeout=3500,
        )

    hover(video)
    check_corner(470, 50)
    button.hover()
    content.evaluate("document.dispatchEvent(new PointerEvent('pointerleave'))")
    chrome.wait_for_function("mediaHandoff")
    video.evaluate("v=>v.style.transform='translate(6px,6px)'")
    check_corner(476, 56)
    video.evaluate("v=>v.style.transform='translateX(520px)'")
    button.wait_for(state="hidden")
    video.evaluate("v=>v.style.transform=''")
    hover(video)
    video.evaluate("v=>v.style.transform='translate(62px,30px)'")
    check_corner(532, 80)
    video.evaluate("""v=>{
        v.style.transition='transform 180ms linear';
        v.style.transform='translate(30px,10px)';
    }""")
    check_corner(500, 60)
    chrome.wait_for_timeout(200)
    content.evaluate("lookups.hits=0")
    chrome.wait_for_timeout(250)
    assert content.evaluate("lookups.hits") == 0
    old_mode = chrome.evaluate("state.settings.appearance.sidebar_mode")
    chrome.evaluate("send('SaveSettings',{key:'sidebar_mode',value:'compact'})")
    content.wait_for_function("w => innerWidth < w", arg=area["width"])
    chrome.wait_for_timeout(350)
    offset = area["width"] - content.evaluate("innerWidth")
    assert offset > 0
    check_corner(500, 60, left=offset)
    chrome.evaluate("zoomIn()")
    check_corner(500, 60, zoom=1.1, left=offset)
    chrome.evaluate("zoomReset()")
    check_corner(500, 60, left=offset)
    chrome.evaluate("value=>send('SaveSettings',{key:'sidebar_mode',value})", old_mode)
    check_corner(500, 60)
    print(
        "Stationary pointer, animated movement, idle, sidebar and zoom passed",
        flush=True,
    )

    # A nested scrollport clips inside its border, independently of video size.
    video.evaluate("""v=>{
        const clip = document.createElement('div');
        clip.id='clip';
        clip.style='width:360px;height:180px;border:8px solid;overflow:hidden';
        v.style='margin:0';
        v.before(clip);
        clip.append(v);
    }""")
    clip = content.locator("#clip")
    check_corner(418, 58)
    clip.evaluate("el=>el.style.width='310px'")
    check_corner(368, 58)
    clip.evaluate("el=>el.scrollTo(50,20)")
    check_corner(368, 58)
    chrome.wait_for_timeout(150)
    clip.evaluate("el=>el.style.transform='translate(20px,15px)'")
    check_corner(388, 73)
    clip.evaluate("el=>el.style.transform='translateX(460px)'")
    button.wait_for(state="hidden")
    clip.evaluate("""el=>{
        const v=el.querySelector('video');
        v.removeAttribute('style');
        el.replaceWith(v);
    }""")
    print("Nested clipping, scroll, movement and exit passed", flush=True)
    content.mouse.move(10, 10)
    content.locator("audio").last.hover()
    chrome.wait_for_timeout(350)
    button.wait_for(state="hidden", timeout=2000)
    hover(video)
    button.hover()
    content.evaluate("document.dispatchEvent(new PointerEvent('pointerleave'))")
    content.evaluate("""() => {
        window.ipc.postMessage(JSON.stringify({cmd:'download_media',token:0,tab_id:'',action:'idm'}));
        document.querySelector('video').controlsList.add('nodownload');
    }""")
    button.click()
    chrome.locator("#media-preparing.failed").wait_for()
    assert not chrome.evaluate("state.downloads.length") and not receiver.exists()
    chrome.evaluate("closeDownloadPanel()")
    content.evaluate(
        "document.querySelector('video').controlsList.remove('nodownload')"
    )
    # Hold resolution beyond the 3.2-second peek and check the panel both
    # before and after WebView2 takes ownership of the direct transfer.
    chrome.emulate_media(reduced_motion="reduce")
    hover(video)
    assert face.evaluate("el=>getComputedStyle(el).animationName") == "none"
    content.evaluate("""() => {
        const download=window.__ventusDownloadMedia;
        const wait=new Promise(resolve=>window.releaseMedia=resolve);
        Object.defineProperty(window,'__ventusDownloadMedia',{value:async (...args)=>{
            await wait;
            Object.defineProperty(window,'__ventusDownloadMedia',{value:download});
            return download(...args);
        }});
    }""")
    button.click()
    preparing.wait_for(timeout=1500)
    assert preparing.inner_text() == "Preparing download…"
    assert (
        # The current reduced-motion theme retains progress indicators.
        preparing.evaluate("el=>getComputedStyle(el,'::before').animationName")
        == "spin"
    )
    assert (
        chrome.locator("#download-panel").evaluate(
            "el=>getComputedStyle(el).animationName"
        )
        == "none"
    )
    assert not chrome.locator(".dl-panel-empty:visible").count()
    chrome.wait_for_timeout(3400)
    assert preparing.is_visible() and not chrome.evaluate("state.downloads.length")
    # Returning the pointer to the page can clear the hover while the native
    # click is still in flight. The button must retain the original player.
    content.mouse.move(10, 10)
    chrome.wait_for_timeout(150)
    content.evaluate("window.releaseMedia()")
    sample = completed(".webm")
    preparing.wait_for(state="hidden")
    assert sample.read_bytes() == server.video
    assert chrome.evaluate("state.downloads[0].url") == origin + "sample.webm"
    chrome.evaluate("closeDownloadPanel()")
    chrome.emulate_media(reduced_motion="no-preference")
    print("Immediate feedback, delayed handoff and error state passed", flush=True)
    tone = save(audio, "tone.wav", server.audio)
    assert (
        chrome.evaluate("state.downloads.find(d=>d.filename.endsWith('.wav')).url")
        == server.cdn + "/tone.wav"
    )
    assert "temporary" not in Path(str(tone) + ":Zone.Identifier").read_text()
    with sqlite3.connect(root / "neura.db") as db:
        assert (
            db.execute(
                "SELECT url FROM downloads WHERE filename=?", (tone.name,)
            ).fetchone()[0]
            == server.cdn + "/tone.wav"
        )
    print("Cross-origin query excluded from history and file metadata", flush=True)
    hover(video)
    button.click(button="right")
    chrome.get_by_text("Send URL to Internet Download Manager", exact=True).click()
    for _ in range(100):
        if receiver.exists():
            break
        chrome.wait_for_timeout(50)
    assert receiver.read_text().splitlines() == ["/d", origin + "sample.webm?x=1&y=2"]
    assert chrome.evaluate("state.downloads.length") == 2
    print("IDM handoff passed with a recording executable", flush=True)
    content.evaluate("""async () => {
        const img = document.createElement('img');
        img.src='/tile.png';
        document.body.append(img);
        await img.decode();
        await (await fetch('/unlinked.wav?secret=test')).arrayBuffer();
    }""")
    compact = content.evaluate("window.__ventusDownloadMedia(0,'list')")
    assert any(
        r.get("name") == "unlinked.wav" and r["url"].startswith("sha256:")
        for r in compact
    )
    assert "secret=test" not in json.dumps(compact)
    for name, data in [("tile.png", server.image), ("unlinked.wav", server.audio)]:
        chrome.evaluate("openDownloadPanel(false)")
        chrome.locator("#dl-media-btn").click()
        choices = chrome.locator("#media-choices")
        choice = choices.locator("button", has_text=name)
        choice.wait_for()
        assert choice.count() == 1
        assert (
            "secret" not in choices.inner_text()
            and "restricted.wav" not in choices.inner_text()
        )
        choice.click()
        path = completed(Path(name).suffix)
        assert path.read_bytes() == data
        chrome.evaluate("closeDownloadPanel()")
    print("DOM image and network-only audio saved intact", flush=True)
    cdp = content.context.new_cdp_session(content)

    def obj(expression):
        return cdp.send("Runtime.evaluate", {"expression": expression})["result"][
            "objectId"
        ]

    props = cdp.send(
        "Runtime.getProperties", {"objectId": obj("window.__ventusDownloadMedia")}
    )
    script = next(
        p["value"]["value"]["scriptId"]
        for p in props["internalProperties"]
        if p["name"] == "[[FunctionLocation]]"
    )

    def listeners():
        return sum(
            e["scriptId"] == script and e["type"] != "message"
            for target in ["window", "document"]
            for e in cdp.send(
                "DOMDebugger.getEventListeners", {"objectId": obj(target)}
            )["listeners"]
        )

    menu = chrome.locator("#context-menu")

    def right_click_saves(target, label, suffix, data):
        target.click(button="right")
        menu.get_by_text(label, exact=True).click()
        assert completed(suffix).read_bytes() == data
        preparing.wait_for(state="hidden")
        chrome.evaluate("closeDownloadPanel()")

    for visible in (False, True):
        chrome.evaluate("openSettings('general')")
        chrome.locator("#toggle-media-hover-button").click()
        chrome.wait_for_function(
            "v=>state.settings.downloads.media_hover_button===v", arg=visible
        )
        chrome.evaluate("closeSettings()")
        content.mouse.move(10, 10)
        video.hover()
        chrome.wait_for_timeout(300)
        assert button.is_visible() == visible
        assert not chrome.locator("#dl-media-btn").evaluate("b=>b.hidden")
        if not visible:
            image = content.locator("img").first
            image.evaluate(
                "img=>img.style.cssText='position:fixed;top:60px;left:520px;width:220px;height:120px'"
            )
            image.hover()
            chrome.wait_for_timeout(200)
            assert button.is_hidden()
            image.evaluate("img=>img.style.cssText+=';width:40px;height:40px'")
            right_click_saves(video, "Download video", ".webm", server.video)
            right_click_saves(image, "Download image", ".png", server.image)
            # A site with its own menu, such as YouTube, keeps the first right-click.
            content.evaluate("addEventListener('contextmenu',e=>e.preventDefault(),{once:true})")
            video.click(button="right")
            chrome.wait_for_timeout(500)
            assert not menu.is_visible()
            right_click_saves(video, "Download video", ".webm", server.video)
            # A picture over a player offers both, and what is behind the player stays out.
            content.evaluate("""()=>{
                const v=document.querySelector('video'), r=v.getBoundingClientRect();
                const over=document.querySelector('img').cloneNode();
                over.id='over';
                over.style.cssText=`position:absolute;width:60px;height:60px;left:${r.left+20+scrollX}px;top:${r.top+20+scrollY}px`;
                document.body.append(over);
            }""")
            right_click_saves(content.locator("#over"), "Download image", ".png", server.image)
            right_click_saves(content.locator("#over"), "Download video", ".webm", server.video)
            content.evaluate("document.getElementById('over').remove()")
            # A page that hangs right after the click still gets one menu. Windows may deliver the
            # click itself up to a second after the page is back.
            hang = """() => {
                const ipc=window.ipc;
                const postMessage=message=>{
                    ipc.postMessage(message);
                    if (JSON.parse(message).cmd!=='context_menu') return;
                    Object.defineProperty(window,'ipc',{value:ipc,configurable:true});
                    window.clickedAt=Date.now();
                    while(Date.now()<clickedAt+1500);
                };
                Object.defineProperty(window,'ipc',{value:{postMessage},configurable:true});
            }"""
            chrome.evaluate("""() => {
                window.menuTimes=[];
                window.realShow=__neura.showContextMenu;
                __neura.showContextMenu=data=>{ menuTimes.push(Date.now()); realShow(data); };
            }""")
            content.evaluate(hang)
            video.click(button="right")
            menu.wait_for()
            content.evaluate("clickedAt")
            chrome.evaluate("closeContextMenu()")
            chrome.wait_for_timeout(1500)
            assert chrome.evaluate("menuTimes.length") == 1, "The late answer opened the menu again"
            # What closes a menu also stops one that is still waiting.
            chrome.evaluate("""() => {
                menuTimes.length=0;
                window.closing=setInterval(()=>send('CloseContextMenu'),20);
            }""")
            content.evaluate(hang)
            video.click(button="right")
            content.evaluate("clickedAt")
            chrome.wait_for_timeout(1500)
            chrome.evaluate("clearInterval(closing)")
            assert chrome.evaluate("menuTimes") == []
            chrome.evaluate("() => { __neura.showContextMenu=realShow; }")
            print("Busy page: one menu, or none once closed", flush=True)
            # Two frames deep, with padding and rotation.
            content.evaluate("""url=>{
                const f=document.createElement('iframe');
                f.id='deep';
                f.src=url;
                f.style.cssText='position:fixed;top:60px;left:520px;width:460px;height:240px;border:7px solid;padding:90px 0 0 60px;transform:rotate(4deg)';
                document.body.append(f);
            }""", server.cdn + "/embed")
            deep = content.frame_locator("#deep").frame_locator("iframe").locator("video")
            deep.wait_for()
            chrome.wait_for_timeout(700)
            right_click_saves(deep, "Download video", ".webm", server.other)
            content.evaluate("document.getElementById('deep').remove()")
            # A picture in a frame has the usual items as well.
            content.evaluate("""()=>{
                const f=document.createElement('iframe');
                f.id='framed';
                f.srcdoc=`<img src="${document.querySelector('img').currentSrc}" width=200 height=120>`;
                f.style.cssText='position:fixed;top:60px;left:520px';
                document.body.append(f);
            }""")
            framed = content.frame_locator("#framed").locator("img")
            framed.evaluate("img=>img.decode()")
            chrome.wait_for_timeout(700)
            framed.click(button="right")
            menu.get_by_text("Copy image address", exact=True).wait_for()
            chrome.evaluate("closeContextMenu()")
            right_click_saves(framed, "Download image", ".png", server.image)
            content.evaluate("document.getElementById('framed').remove()")
            content.mouse.click(700, 20, button="right")
            menu.wait_for()
            assert "Download" not in menu.inner_text(), menu.inner_text()
            chrome.evaluate("closeContextMenu()")
            print("Right-click downloads passed with the button off", flush=True)
            image.evaluate("img=>img.removeAttribute('style')")
            chrome.evaluate("openDownloadPanel(false)")
            chrome.locator("#dl-media-btn").click()
            chrome.locator("#media-choices button", has_text="sample.webm").wait_for()
            chrome.evaluate("closeDownloadPanel()")
    print("Hidden button leaves Page media usable", flush=True)
    initial = listeners()
    assert initial > 0
    for enabled in (False, True):
        chrome.evaluate("openSettings('general')")
        chrome.locator("#toggle-media-detection").click()
        chrome.wait_for_function(
            "v=>state.settings.downloads.media_detection===v", arg=enabled
        )
        chrome.evaluate("closeSettings()")
        content.wait_for_function("v=>!!window.__ventusDownloadMedia===v", arg=enabled)
        assert chrome.locator("#dl-media-btn").evaluate("b=>b.hidden") != enabled
        if not enabled:
            assert listeners() == 0
            video.click(button="right")
            menu.wait_for()
            assert "Download" not in menu.inner_text(), menu.inner_text()
            chrome.evaluate("closeContextMenu()")
            # Creation of child windows used to walk the DOM with detection off.
            content.evaluate("""async () => {
                window.frameScans=0;
                const query=document.querySelectorAll.bind(document);
                document.querySelectorAll=s=>{
                    if (s==='iframe,frame' || s==='*') frameScans++;
                    return query(s);
                };
                await Promise.all(Array.from({length:8},()=>new Promise(resolve=>{
                    const f=document.createElement('iframe');
                    f.hidden=true;
                    f.srcdoc='<p>fixture</p>';
                    f.onload=resolve;
                    document.body.append(f);
                })));
            }""")
            content.evaluate("lookups.hits = lookups.resources = 0")
            content.mouse.move(10, 10)
            content.mouse.move(310, 100, steps=24)
            chrome.wait_for_timeout(150)
            assert content.evaluate("lookups") == {"hits": 0, "resources": 0}
            assert content.evaluate("frameScans") == 0
            print(
                "Disabled detector made zero frame scans for eight iframes", flush=True
            )
            print(
                f"Disabled on live tab: {initial} detector listeners reduced to zero",
                flush=True,
            )
            content.reload()
            content.wait_for_function("document.querySelector('video').readyState>=1")
            assert content.evaluate("typeof window.__ventusDownloadMedia==='undefined'")
        with sqlite3.connect(root / "neura.db") as db:
            saved = db.execute(
                "SELECT value FROM settings WHERE key='app_settings'"
            ).fetchone()[0]
            assert json.loads(saved)["downloads"]["media_detection"] == enabled
        content.mouse.move(10, 10)
        video.hover()
        chrome.wait_for_timeout(450)
        assert button.is_visible() == enabled
    print("Live toggle and persistence passed", flush=True)
    # A scrolling feed with a separate layer covering the player. The page's
    # MediaSource cannot itself be saved, but the article has a public permalink.
    content.evaluate("""() => {
        document.body.innerHTML = '<article><time>edited</time><section>' +
          '<a id="post" href="/post"><time>today</time></a>' +
          '<div style="position:relative;width:420px;height:220px;margin:50px 0">' +
          '<video style="width:100%;height:100%;pointer-events:none" controlslist="nodownload"></video>' +
          '<div id="controls" style="position:absolute;inset:0"></div></div></section></article>' +
          '<article style="height:1600px">Another post</article>';
        const v=document.querySelector('video');
        v.src=URL.createObjectURL(new MediaSource());
    }""")
    controls = content.locator("#controls")
    # A recycled feed player must not resolve a delayed click to the next post.
    hover(controls)
    token = chrome.evaluate("mediaCandidate.token")
    content.mouse.move(10, 10)
    button.wait_for(state="hidden")
    content.evaluate("document.getElementById('post').href='/unrelated'")
    assert content.evaluate("t=>window.__ventusDownloadMedia(t,'save')", token) is None
    content.evaluate("document.getElementById('post').href='/post'")
    hover(controls)
    before = button.bounding_box()
    content.evaluate("window.scrollBy(0,45)")
    chrome.wait_for_function(
        "top=>Math.abs(document.getElementById('media-download').getBoundingClientRect().top - top + 45)<2",
        arg=before["y"],
    )
    assert button.get_attribute("data-idm") == "false"
    button.click()
    preparing.wait_for(timeout=1500)
    chrome.wait_for_function(
        "url=>state.downloads.some(d=>d.url===url && d.status==='complete')",
        arg=origin + "post",
        timeout=45000,
    )
    assert completed(".webm").read_bytes() == server.video
    preparing.wait_for(state="hidden")
    chrome.evaluate("closeDownloadPanel()")
    print("Scrolling feed, overlaid controls and public stream passed", flush=True)
    # Never send a multi-post feed to the resolver when no permalink exists.
    content.evaluate("document.getElementById('post').removeAttribute('href')")
    hover(controls)
    button.click()
    chrome.locator("#media-preparing.failed").wait_for()
    assert "Open the post" in preparing.inner_text()
    chrome.evaluate("closeDownloadPanel()")
    # A quoted video has a closer permalink than the surrounding post.
    # Its timestamp is a labelled anchor with plain text and no <time>.
    content.evaluate("""() => {
        document.querySelector('article').insertAdjacentHTML('afterbegin',
            '<a href="/unrelated"><time>earlier</time></a>');
        const post = document.getElementById('post');
        post.href='/quality.m3u8';
        post.textContent='22h';
        post.id='entry-42-time';
    }""")
    hover(controls)
    button.click(button="right")
    chrome.get_by_text("Choose quality…", exact=True).click()
    options = chrome.locator("#media-choices button")
    options.first.wait_for(timeout=35000)
    assert options.all_inner_texts()[:2] == ["360p", "180p"], chrome.locator(
        "#media-choices"
    ).inner_text()
    options.get_by_text("180p", exact=True).click()
    preparing.wait_for(timeout=1500)
    selected = completed(".mp4", 45000)
    preparing.wait_for(state="hidden")
    probe = ffprobe(selected, "-show_format", "-show_streams")
    assert (
        "mp4" in probe["format"]["format_name"]
        and float(probe["format"]["duration"]) >= 1.9
    )
    assert {(s["codec_name"], s.get("height")) for s in probe["streams"]} == {
        ("h264", 180),
        ("aac", None),
    }
    chrome.evaluate("closeDownloadPanel()")
    print("Selected 180p from 360p/180p, verified H.264 and AAC in MP4", flush=True)
    content.evaluate("fetch('/alternate.m3u8').then(r=>r.text())")
    chrome.evaluate("openDownloadPanel(false)")
    chrome.locator("#dl-media-btn").click()
    chrome.locator("#media-choices button", has_text="alternate.m3u8").click()
    chrome.locator("#media-choices button", has_text="Automatic").click(timeout=35000)
    chrome.wait_for_function(
        "state.downloads.some(d=>d.url.endsWith('/alternate.m3u8') && d.status==='complete')",
        timeout=45000,
    )
    path = chrome.evaluate(
        "state.downloads.find(d=>d.url.endsWith('/alternate.m3u8')).local_path"
    )
    assert {
        s["codec_name"]
        for s in ffprobe(path, "-show_entries", "stream=codec_name")["streams"]
    } == {"h264", "mp3"}
    chrome.evaluate("closeDownloadPanel()")
    print("Automatic stream from Page media retained MP3 audio", flush=True)
    # A real file Blob should stay in WebView2, even with another player around.
    content.evaluate("""async () => {
        const blob=await (await fetch('/sample.webm')).blob();
        const v=document.querySelector('video');
        v.removeAttribute('controlslist');
        v.src=URL.createObjectURL(blob);
    }""")
    content.wait_for_function("document.querySelector('video').readyState>=1")
    hover(controls)
    button.click()
    chrome.wait_for_function(
        "state.downloads.some(d=>d.url.startsWith('blob:') && d.status==='complete')"
    )
    path = chrome.evaluate(
        "state.downloads.find(d=>d.url.startsWith('blob:')).local_path"
    )
    assert Path(path).read_bytes() == server.video
    saved_paths.add(path)
    print("File-backed blob saved intact", flush=True)
    chrome.evaluate("closeDownloadPanel()")
    content.evaluate(
        """async url=>{
        document.body.innerHTML='<video width=200 height=100 src="/sample.webm"></video>' +
            '<iframe id="outer" style="display:block" width=470 height=260></iframe>';
        document.querySelector('#outer').src=url;
        await (await fetch('/no-extension?sign=network')).arrayBuffer();
        performance.clearResourceTimings();
    }""",
        server.cdn.replace("127.0.0.1", "localhost") + "/embed",
    )
    inner = content.frame_locator("#outer").frame_locator("iframe").locator("video")
    inner.wait_for()
    assert inner.evaluate("v=>v.ownerDocument.defaultView!==window.top")
    hover(inner)
    outer = content.locator("#outer")
    nested_frame = content.frame_locator("#outer").locator("iframe")
    # Locator.bounding_box on nested OOPIFs omits iframe borders. Add
    # each content-box origin explicitly in the page's CSS coordinates.
    offsets = [
        el.evaluate("""el=>{const r=el.getBoundingClientRect();
        return [r.x+el.clientLeft,r.y+el.clientTop]}""")
        for el in (outer, nested_frame)
    ]
    rect = inner.evaluate("v=>v.getBoundingClientRect().toJSON()")
    check_corner(
        rect["right"] + sum(x for x, y in offsets),
        rect["top"] + sum(y for x, y in offsets),
    )
    button.click()
    nested = completed(".webm")
    assert nested.read_bytes() == server.other and nested.read_bytes() != server.video
    print("Nested cross-origin iframe saved the correct competing video", flush=True)
    chrome.evaluate("closeDownloadPanel()")
    content.mouse.move(10, 10)
    inner.evaluate("""async v=>{
        const img=document.createElement('img');
        v.width=225;
        img.width=200; img.height=180; img.src='/tile.png';
        v.after(img);
        await img.decode();
    }""")
    hover(content.frame_locator("#outer").frame_locator("iframe").locator("img"))
    assert button.get_attribute("aria-label") == "Download image"
    button.click()
    assert completed(".png").read_bytes() == server.image
    chrome.evaluate("closeDownloadPanel()")
    print("Nested cross-origin image saved intact", flush=True)
    chrome.evaluate("openDownloadPanel(false)")
    chrome.locator("#dl-media-btn").click()
    rows = chrome.locator("#media-choices button", has_text="no-extension")
    rows.first.wait_for()
    assert rows.count() == 2, chrome.locator("#media-choices").inner_text()
    assert "sign=" not in chrome.locator("#media-choices").inner_text()
    rows.last.click()
    assert completed(".webm").read_bytes() == server.other
    print(
        "Extensionless network response survived cleared resource timings", flush=True
    )

    chrome.evaluate("closeDownloadPanel()")
    before = chrome.evaluate("state.downloads.length")
    content.evaluate("""async () => {
        document.body.innerHTML='<video controls width=420 height=210></video><video width=100></video>';
        document.querySelector('video').src=URL.createObjectURL(new MediaSource());
        await Promise.all(['/alternate.m3u8','/quality.m3u8'].map(url=>fetch(url).then(r=>r.text())));
    }""")
    hover(content.locator("video").first)
    button.click()
    chrome.locator("#media-choices button", has_text="quality.m3u8").wait_for()
    chrome.locator("#media-choices button", has_text="alternate.m3u8").wait_for()
    assert chrome.evaluate("state.downloads.length") == before
    print("Ambiguous streams open Page media without starting a transfer", flush=True)
    chrome.evaluate("closeDownloadPanel()")
    content.goto(origin + "post")
    content.wait_for_function("!!window.__ventusDownloadMedia")
    chrome.evaluate("openDownloadPanel(false)")
    chrome.locator("#dl-media-btn").click()
    chrome.locator("#media-choices button", has_text="public.webm").wait_for()
    assert "quality.m3u8" not in chrome.locator("#media-choices").inner_text()
    assert "no-extension" not in chrome.locator("#media-choices").inner_text()
    print("Navigation cleared the previous media list", flush=True)
    chrome.evaluate("closeDownloadPanel()")
    # A watch page often uses hidden audio for UI cues and keeps an empty
    # video element ready for previews. Neither is another stream.
    content.evaluate("""() => {
        document.body.style.margin='50px';
        document.body.innerHTML = '<video width=420 height=210 controls></video>' +
            '<audio src="/tone.wav"></audio>'.repeat(4) + '<video hidden></video>';
        document.querySelector('video').src=URL.createObjectURL(new MediaSource());
    }""")
    hover(content.locator("video").first)
    button.click()
    assert completed(".webm", 45000).read_bytes() == server.video
    assert chrome.locator("#media-choices").is_hidden()
    print("One-click stream ignored four sound effects and a preview slot", flush=True)
    chrome.evaluate("closeDownloadPanel()")
    # A standalone post and its replies can all be articles. Some sites use
    # a generated element ID and a plain-text link back to the current post.
    content.evaluate("""() => {
        const item=document.createElement('article');
        item.innerHTML='<a id="_r_2v_" href="/post">1:56 AM · Sep 30, 2022</a>';
        document.body.append(item,document.createElement('article'));
        item.prepend(document.querySelector('video'));
        item.querySelector('video').src=URL.createObjectURL(new MediaSource());
    }""")
    hover(content.locator("article video"))
    token = chrome.evaluate("mediaCandidate.token")
    result = content.evaluate("t=>window.__ventusDownloadMedia(t,'save')", token)
    assert result == {"stream": origin + "post"}, result
    content.evaluate("""()=>{
        const video = document.querySelector('article video');
        document.body.prepend(video);
        video.src=URL.createObjectURL(new MediaSource());
        document.querySelectorAll('article').forEach(a=>a.remove());
    }""")
    content.evaluate("""async () => {
        document.head.insertAdjacentHTML('beforeend','<meta property="og:type" content="video.other">');
        await Promise.all(['/alternate.m3u8','/quality.m3u8'].map(url=>fetch(url).then(r=>r.text())));
    }""")
    hover(content.locator("video").first)
    button.click()
    assert completed(".webm", 45000).read_bytes() == server.video
    assert chrome.locator("#media-choices").is_hidden()
    chrome.evaluate("closeDownloadPanel()")
    # An actual second player on a watch page must still prevent a guess.
    content.evaluate("""() => {
        const second = document.querySelector('video[hidden]');
        second.src = URL.createObjectURL(new MediaSource());
        second.width = 240;
        second.hidden = false;
    }""")
    hover(content.locator("video").first)
    button.click()
    chrome.locator("#media-choices button", has_text="alternate.m3u8").wait_for()
    print(
        "Watch page resolved multiple playlists but rejected competing players",
        flush=True,
    )
    chrome.evaluate("closeDownloadPanel()")
    # A responsive image must save currentSrc, not the fallback or parent link.
    content.evaluate("""async () => {
        document.body.style.margin="50px";
        document.body.innerHTML='<a href="#opened"><picture><source srcset="/tile.png?chosen">'+
          '<img width=320 height=180 src="/missing"></picture></a>';
        await document.querySelector("img").decode();
    }""")
    photo = content.locator("img")
    hover(photo)
    assert button.get_attribute("aria-label") == "Download image"
    button.click()
    assert completed(".png").read_bytes() == server.image
    chrome.evaluate("closeDownloadPanel()")
    photo.click()
    assert content.url.endswith("#opened")
    for kind in ("blob", "data"):
        photo.evaluate(
            """async (img, kind)=>{
            img.previousElementSibling?.remove();
            const blob=await (await fetch('/tile.png')).blob();
            if (kind==='blob') img.src=URL.createObjectURL(blob);
            else img.src=await new Promise(resolve=>{
                const reader=new FileReader();
                reader.onload=()=>resolve(reader.result);
                reader.readAsDataURL(blob);
            });
            await img.decode();
        }""",
            kind,
        )
        hover(photo)
        assert button.get_attribute("data-idm") == "false"
        button.click()
        assert completed(".png").read_bytes() == server.image
        chrome.evaluate("closeDownloadPanel()")
    print(
        "Responsive, Blob and data images saved intact, link remained clickable",
        flush=True,
    )

    content.evaluate("""() => {
        document.body.innerHTML='<div role="img" style="width:320px;height:180px;background:url(/tile.png)"></div>';
    }""")
    hover(content.locator('[role="img"]'))
    button.click()
    assert completed(".png").read_bytes() == server.image
    chrome.evaluate("closeDownloadPanel()")
    print("CSS image tile saved intact", flush=True)

    # The graphics of a site get no arrow: game pieces, icons, placeholders and backgrounds.
    content.evaluate("""async () => {
        document.body.innerHTML='<div class=piece style="width:95px;height:95px;background:url(/tile.png) 0/100%"></div>'+
          '<div style="width:320px;height:180px;background:url(/tile.png)"></div>'+
          '<img width=95 height=95 src="/tile.png?icon">'+
          '<div style="width:84px;height:84px;overflow:hidden"><img width=180 height=140 src="/tile.png?thumbnail"></div>'+
          '<img width=200 height=150 src="/tile.png?pawn">'.repeat(8)+
          '<img width=150 height=150 src="/tile.png?large-thumbnail">'+
          '<img id=photo width=236 height=118 src="/tile.png?photo">';
        await Promise.all([...document.images].map(img=>img.decode()));
    }""")
    for graphic in content.locator("div, img:not(#photo)").all():
        content.mouse.move(2, 2)
        graphic.hover()
        chrome.wait_for_timeout(400)
        assert button.is_hidden(), graphic.evaluate("el=>el.outerHTML")
    hover(content.locator("#photo"))
    # A viewer over the page: its thumbnails and the photo behind it get no arrow, its photo does,
    # also with many copies and when it is drawn as a background under a transparent image.
    content.evaluate("""async () => {
        document.body.innerHTML='<img style="position:absolute;left:100px;top:330px;width:300px;height:150px" src="/tile.png?behind">'+
          '<div style="position:absolute;inset:0;background:#111"><div id=open style="position:relative;width:480px;height:270px;margin:40px 60px">'+
          '<div style="position:absolute;inset:0;background:url(/tile.png?open) 0/cover"></div>'+
          '<img style="position:absolute;inset:0;width:100%;height:100%;opacity:0" src="/tile.png?open">'+
          '<div style="position:absolute;inset:0;background:#fff;opacity:0.1"></div></div>'+
          '<div id=strip style="position:absolute;top:350px;left:80px">'+
          '<img style="width:84px;height:84px;margin:4px" src="/tile.png?open">'.repeat(4)+'</div></div>';
        await Promise.all([...document.images].map(img=>img.decode()));
    }""")
    for x, y in [(130, 400), (176, 400), (250, 460)]:
        content.mouse.move(2, 600)
        content.mouse.move(x, y)
        chrome.wait_for_timeout(400)
        assert button.is_hidden(), (x, y)
    hover(content.locator("#open"))
    print("Site graphics have no arrow and a photo next to them does", flush=True)

    # Route the public origin to fixtures so this test never contacts TikTok.
    post = "https://www.tiktok.com/@fixture/video/123456789"
    content.route(
        post,
        lambda route: route.fulfill(
            content_type="text/html",
            body="<title>Post</title><script>window.playerFetch=fetch</script>",
        ),
    )

    def local_mp4(route):
        marker = b"A" if "selected" in route.request.url else b"B"
        route.fulfill(
            content_type="video/mp4",
            headers={"Access-Control-Allow-Origin": "*"},
            body=b"0000ftyp" + marker * 4992,
        )

    content.route("https://media.example/*.mp4", local_mp4)
    content.goto(post)
    content.wait_for_function("!!window.__ventusDownloadMedia")
    # A feed can render the playing video underneath a separate presentation
    # layer. Simulate a second preloaded MP4 arriving after the selected one.
    content.evaluate("""() => {
        document.body.style.margin='50px';
        document.body.innerHTML='<article><section data-player-item-id="123456789" '+
          'style="position:relative;width:420px;height:210px">'+
          '<video width=420 height=210 style="opacity:0"></video>'+
          '<div id="surface" style="position:absolute;inset:0"></div></section></article><article></article>';
        const v=document.querySelector('video');
        v.src=URL.createObjectURL(new MediaSource());
        Object.defineProperties(v,{readyState:{value:4},duration:{value:12.4}});
        const name='https://media.example/selected.mp4';
        const video={duration:12,downloadAddr:name,bitrateInfo:[{PlayAddr:{UrlList:[name],DataSize:"5000"}}]};
        const data=document.createElement('script');
        data.type='application/json';
        data.id='__UNIVERSAL_DATA_FOR_REHYDRATION__';
        data.textContent=JSON.stringify({__DEFAULT_SCOPE__:{'webapp.video-detail':{
            itemInfo:{itemStruct:{id:'123456789',video}}}}});
        document.head.append(data);
        return Promise.all([name,'https://media.example/preview.mp4'].map(async url=>{
            const response=await window.playerFetch(url);
            return (await response.blob()).size;
        }));
    }""")
    hover(content.locator("#surface"))
    token = chrome.evaluate("mediaCandidate.token")
    assert (
        content.evaluate(
            """async t=>{
        const {browser}=await window.__ventusDownloadMedia(t,'save');
        return (await (await fetch(browser)).text()).slice(8);
    }""",
            token,
        )
        == "A" * 4992
    )
    content.evaluate(
        "document.querySelector('section').dataset.playerItemId='987654321'"
    )
    assert content.evaluate("t=>window.__ventusDownloadMedia(t,'save')", token) is None
    # This synthetic save called the detector directly. Mirror the native
    # click handler's dismissal before hovering over the next rendition.
    chrome.evaluate("hideMediaDownload()")
    content.evaluate("""()=>{
        document.querySelector('section').dataset.playerItemId='123456789';
        Object.defineProperty(document.querySelector('video'),'currentSrc',{
            value:'https://media.example/selected.mp4'
        });
    }""")
    hover(content.locator("#surface"))
    token = chrome.evaluate("mediaCandidate.token")
    result = content.evaluate("t=>window.__ventusDownloadMedia(t,'save')", token)
    assert result["browser"].startswith("blob:https://www.tiktok.com/")
    print(
        "Matched stream and direct playback and rejected a recycled feed card",
        flush=True,
    )


def public_sites(chrome, root):
    """Opt-in live checks. Compare saved files with the exact source of each player."""
    import hashlib
    from urllib.parse import urlparse

    chrome.set_default_timeout(15000)
    chrome.wait_for_function("window.__neura && state.settings?.downloads")
    for page_url, target in [
        (
            "https://www.w3schools.com/html/tryit.asp?filename=tryhtml5_video_bear",
            "movie.mp4",
        ),
        (
            "https://developer.mozilla.org/en-US/docs/Web/HTML/Reference/Elements/video",
            "flower.",
        ),
        (
            "https://www.w3schools.com/html/tryit.asp?filename=tryhtml_images_trulli",
            "pic_trulli.jpg",
        ),
    ]:
        image = target.endswith(".jpg")
        host = urlparse(page_url).hostname
        chrome.evaluate("url=>send('Navigate',{url})", page_url)
        player = None
        for i in range(120):
            chrome.wait_for_timeout(250)
            content = next(
                (p for p in chrome.context.pages if urlparse(p.url).hostname == host),
                None,
            )
            if content:
                for frame in content.frames:
                    try:
                        for v in frame.locator(
                            'img[src*="trulli"]' if image else "video"
                        ).all():
                            if target in v.evaluate("v=>v.currentSrc", timeout=1200):
                                player = v
                                break
                    except Exception:
                        continue
                    if player:
                        break
            if player:
                break
        assert player, [
            (p.url.split("?")[0][:100], p.title()) for p in chrome.context.pages
        ]
        if not image:
            assert frame != content.main_frame
        print(
            "Live image" if image else "Live iframe",
            host,
            frame.url.split("?")[0][:80],
            flush=True,
        )
        player.scroll_into_view_if_needed()
        if image:
            player.evaluate("v=>v.decode()")
        else:
            player.evaluate("v=>{v.muted=true; v.play().catch(()=>{});}")
        chrome.wait_for_timeout(900)
        player.hover(timeout=8000)
        button = chrome.locator("#media-download")
        try:
            button.wait_for(timeout=4000)
        except Exception:
            print(
                "Player",
                player.bounding_box(),
                player.evaluate(
                    "v=>[v.currentSrc.split('?')[0],v.readyState,v.error?.code,v.controlsList?.value]"
                ),
                flush=True,
            )
            chrome.evaluate("openDownloadPanel(false)")
            chrome.locator("#dl-media-btn").click()
            chrome.wait_for_timeout(1000)
            print(chrome.locator("#media-choices").inner_text()[:500])
            raise
        src = player.evaluate("v=>v.currentSrc")
        box = player.bounding_box()
        marker = button.bounding_box()
        assert box["x"] <= marker["x"] <= box["x"] + box["width"], (box, marker)
        previous = chrome.evaluate("state.downloads.map(d=>d.id)")
        button.click()
        try:
            path = chrome.wait_for_function(
                "old=>state.downloads.find(d=>!old.includes(d.id)&&d.status==='complete')?.local_path",
                arg=previous,
                timeout=30000,
            ).json_value()
        except Exception:
            print(
                chrome.locator("#media-preparing").text_content(),
                chrome.evaluate("state.downloads.map(d=>[d.filename,d.status])"),
            )
            raise
        path = Path(path)
        assert path.name.startswith(host.removeprefix("www.") + "_"), path
        assert src == player.evaluate("v=>v.currentSrc")
        expected = player.evaluate("""async v=>{
            const r=await fetch(v.currentSrc);
            if (r.status!==200) throw Error('HTTP '+r.status);
            const digest=await crypto.subtle.digest('SHA-256',await r.arrayBuffer());
            return [...new Uint8Array(digest)].map(c=>c.toString(16).padStart(2,'0')).join('');
        }""")
        assert hashlib.sha256(path.read_bytes()).hexdigest() == expected
        stream = ffprobe(path, "-select_streams", "v:0", "-show_streams")["streams"][0]
        assert [stream["width"], stream["height"]] == player.evaluate(
            "v=>[v.videoWidth||v.naturalWidth,v.videoHeight||v.naturalHeight]"
        )
        print(
            "Verified",
            path.name,
            path.stat().st_size,
            stream["codec_name"],
            stream["width"],
            stream["height"],
            expected,
            flush=True,
        )
        chrome.evaluate("closeDownloadPanel()")


def verify_tiktok_file(path, probe, duration, playback, file_hash):
    """Match the original MP4 byte for byte, then actually decode its audio."""
    import hashlib

    assert playback is not None, "No matching playback response"
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    if file_hash and re.fullmatch("[0-9a-fA-F]{32}", file_hash):
        assert (
            hashlib.md5(path.read_bytes(), usedforsecurity=False).hexdigest()
            == file_hash.lower()
        ), "Wrong post file hash"
    else:
        assert digest == hashlib.sha256(playback.body()).hexdigest(), (
            "Saved a different MP4"
        )
    audio = next(s for s in probe["streams"] if s["codec_type"] == "audio")
    assert abs(float(audio["duration"]) - duration) < 1
    audio_log = subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-hide_banner",
            "-xerror",
            "-i",
            str(path),
            "-map",
            "0:a:0",
            "-af",
            "volumedetect",
            "-f",
            "null",
            "-",
        ],
        capture_output=True,
        check=True,
    ).stderr
    peak = re.search(rb"max_volume: (-?[\d.]+) dB", audio_log)
    assert peak and float(peak[1]) > -70, "Silent or undecodable audio"
    print(
        "Matched playback, saved SHA-256", digest, "peak dB", float(peak[1]), flush=True
    )


def public_player(chrome, url):
    """Exercise the actual overlay on a single public VOD page in a fresh profile."""
    from urllib.parse import urlparse

    host = urlparse(url).hostname
    assert url.startswith("https://") and host
    tiktok = host == "www.tiktok.com" and "/video/" in urlparse(url).path
    responses = {}

    def observe(response):
        if response.status == 200 and response.headers.get(
            "content-type", ""
        ).startswith("video/mp4"):
            responses[response.url] = response

    if tiktok:
        chrome.context.on("response", observe)
    chrome.set_default_timeout(25000)
    chrome.wait_for_function("window.__neura && state.settings?.downloads")
    chrome.evaluate("url=>send('Navigate',{url})", url)
    for _ in range(150):
        chrome.wait_for_timeout(200)
        content = next(
            (p for p in chrome.context.pages if urlparse(p.url).hostname == host), None
        )
        if content:
            break
    assert content, "Page unavailable"
    player = content.locator("video:visible").first
    if tiktok:
        post = urlparse(url).path.rstrip("/").split("/")[-1]
        assert post.isdecimal()
        player = content.locator(f'[data-player-item-id="{post}"] video').first
    player.wait_for(timeout=35000)
    player.evaluate("v=>{v.muted=true; v.play().catch(()=>{});}")
    content.wait_for_function(
        "v=>v.readyState>=1 && Number.isFinite(v.duration) && v.duration>0",
        arg=player.element_handle(),
    )
    chrome.wait_for_timeout(1500)
    # Dismiss the optional sign-up prompt if it covers the public reel.
    if host == "www.instagram.com":
        close = content.locator(
            '[role=dialog] [aria-label="Close"],[role=dialog] [aria-label="Tutup"]'
        ).first
        if close.is_visible():
            close.click()
    duration = player.evaluate("v=>v.duration")
    if tiktok:
        candidates = player.evaluate("""v=>{
            const data=JSON.parse(document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__').textContent);
            const item=data.__DEFAULT_SCOPE__['webapp.video-detail'].itemInfo.itemStruct;
            if (item.id!==v.closest('[data-player-item-id]').dataset.playerItemId) return [];
            return Object.fromEntries(item.video.bitrateInfo.flatMap(b=>b.PlayAddr.UrlList.map(url=>[url,b.PlayAddr.FileHash])));
        }""")
        originals = [responses[u] for u in candidates if u in responses]
        assert originals, "Post did not load an identifiable MP4"
    print(
        host,
        "player source",
        player.evaluate("v=>v.currentSrc.split(':')[0]"),
        "duration",
        duration,
        "elements",
        content.locator("video,audio").count(),
        flush=True,
    )
    assert duration and 0 < duration < 600
    player.hover(position={"x": 60, "y": 80}, force=True)
    button = chrome.locator("#media-download")
    button.wait_for(timeout=8500)
    button.click()
    chrome.wait_for_function(
        """()=>!document.querySelector('#media-choices').hidden ||
        document.querySelector('#media-preparing.failed') ||
        state.downloads.some(d=>['complete','failed','cancelled'].includes(d.status))""",
        timeout=420000,
    )
    assert chrome.locator("#media-choices").is_hidden(), "Opened Page media"
    data = chrome.evaluate("state.downloads.map(d=>[d.status,d.local_path])")
    assert len(data) == 1 and data[0][0] == "complete", data
    path = Path(data[0][1])
    assert path.name.startswith(host.removeprefix("www.") + "_")
    probe = ffprobe(path, "-show_streams", "-show_format")
    saved_duration = float(probe["format"]["duration"])
    tracks = [
        (s["codec_type"], s["codec_name"], s.get("height")) for s in probe["streams"]
    ]
    print("Saved", path.name, path.stat().st_size, saved_duration, tracks, flush=True)
    assert any(t[0] == "video" for t in tracks)
    assert abs(duration - saved_duration) < 1, "Saved a different duration"
    if tiktok:
        assert chrome.evaluate("state.downloads[0].url.startsWith('blob:')"), (
            "Re-requested the video"
        )
        original = next(
            (
                r
                for r in originals
                if int(r.headers.get("content-length", 0)) == path.stat().st_size
            ),
            None,
        )
        verify_tiktok_file(
            path,
            probe,
            duration,
            original,
            candidates[original.url] if original else None,
        )


def run(root, server, pw):
    with sqlite3.connect(root / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        settings = {
            "downloads": {
                "default_folder": str(root),
                "ask_where_to_save": False,
                "media_hover_button": True,
            }
        }
        db.executemany(
            "INSERT INTO settings VALUES (?,?)",
            [("app_settings", json.dumps(settings)), ("onboarding_done", "true")],
        )
    db.close()
    folder = root / "Internet Download Manager"
    folder.mkdir()
    (folder / "receiver.rs").write_text(
        'fn main(){std::fs::write(std::env::current_exe().unwrap().with_file_name("args.txt"),'
        'std::env::args().skip(1).collect::<Vec<_>>().join("\\n")).unwrap();}'
    )
    subprocess.run(["rustc", "receiver.rs", "-o", "IDMan.exe"], cwd=folder, check=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        VENTUS_DATA_DIR=str(root),
        # Without the second one, a window that others cover stops drawing.
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port} --disable-backgrounding-occluded-windows",
    )
    env["ProgramFiles(x86)"] = str(root)
    env["ProgramFiles"] = str(root)
    if (EXE.parent / "media-tools").is_dir():
        # The test runner needs FFprobe for assertions. The browser must be
        # able to save streams without any third-party tools on the system PATH.
        windows = os.environ["SystemRoot"]
        env["PATH"] = os.pathsep.join([str(Path(windows) / "System32"), windows])
        for binary in ("yt-dlp.exe", "ffmpeg.exe", "ffprobe.exe"):
            assert not shutil.which(binary, path=env["PATH"])
        print("Testing the installed media tools with a Windows-only PATH", flush=True)
    proc = subprocess.Popen([EXE, "--new-window"], env=env, cwd=root)
    try:
        for _ in range(200):
            time.sleep(0.25)
            assert proc.poll() is None
            try:
                browser = pw.chromium.connect_over_cdp(
                    f"http://127.0.0.1:{port}", timeout=1800
                )
                break
            except Exception:
                pass
        else:
            raise RuntimeError("Debug window unavailable")
        chrome = browser.contexts[0].pages[0]
        chrome.on("pageerror", lambda err: print(err, flush=True))
        browser.new_browser_cdp_session().send(
            "Browser.setDownloadBehavior", {"behavior": "default"}
        )
        if url := os.environ.get("VENTUS_TEST_PLAYER_URL"):
            return public_player(chrome, url)
        if os.environ.get("VENTUS_TEST_PUBLIC_MEDIA") == "1":
            return public_sites(chrome, root)
        exercise(
            chrome,
            root,
            f"http://127.0.0.1:{server.server_port}/",
            server,
            folder / "args.txt",
        )
    except Exception:
        if "chrome" in locals() and not chrome.is_closed():
            print("Views", [(p.url[:85], p.title()[:60]) for p in chrome.context.pages])
            print(
                chrome.evaluate("""()=>[typeof window.__neura, document.querySelector('#media-preparing')?.textContent,
                window.__neura && state.downloads.map(d=>[d.filename,d.status])]""")
            )
        raise
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def make_stream(root):
    master = "#EXTM3U\n"
    for h in (180, 360, 144):
        subprocess.run(
            [
                "ffmpeg",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                f"color=c=blue:s={h * 16 // 9}x{h}:r=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440",
                "-t",
                "2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-preset",
                "ultrafast",
                "-c:a",
                "libmp3lame" if h == 144 else "aac",
                "-f",
                "hls",
                "-hls_time",
                "1",
                "-hls_list_size",
                "0",
                f"{h}.m3u8",
            ],
            cwd=root,
            check=True,
        )
        if h == 144:
            (root / "alternate.m3u8").write_text(
                '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=144000,RESOLUTION=256x144,CODECS="avc1.42e01e,mp4a.40.34"\n144.m3u8\n'
            )
        else:
            master += f'#EXT-X-STREAM-INF:BANDWIDTH={h * 1000},RESOLUTION={h * 16 // 9}x{h},CODECS="avc1.42e01e,mp4a.40.2"\n{h}.m3u8\n'
    (root / "quality.m3u8").write_text(master)


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp,
        ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server,
        ThreadingHTTPServer(("127.0.0.1", 0), Handler) as cdn,
        sync_playwright() as pw,
    ):
        root = Path(tmp)
        make_stream(root)
        server.stream = {
            "/" + f.name: f.read_bytes()
            for f in root.iterdir()
            if f.suffix in (".ts", ".m3u8")
        }
        cdn.stream = {}
        for source, name in [
            ("color=c=blue:s=320x160", "sample.webm"),
            ("sine=frequency=440", "tone.wav"),
            ("color=c=green:s=320x180:r=1:d=1", "tile.png"),
        ]:
            subprocess.run(
                [
                    "ffmpeg",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    source,
                    "-t",
                    "2",
                    str(root / name),
                ],
                check=True,
            )
        subprocess.run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=320x160",
                "-t",
                "1",
                str(root / "second.webm"),
            ],
            check=True,
        )
        server.other = (root / "second.webm").read_bytes()
        server.image = (root / "tile.png").read_bytes()
        (root / "tile.png").unlink()
        cdn.nested = f"http://127.0.0.1:{server.server_port}"
        server.video = (root / "sample.webm").read_bytes()
        server.audio = cdn.audio = (root / "tone.wav").read_bytes()
        (root / "sample.webm").unlink()
        (root / "tone.wav").unlink()
        server.cdn = f"http://127.0.0.1:{cdn.server_port}"
        for host in (server, cdn):
            threading.Thread(target=host.serve_forever, daemon=True).start()
        try:
            run(root, server, pw)
        finally:
            server.shutdown()
            cdn.shutdown()
