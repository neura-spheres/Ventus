"""Debug WebView2 smoke test. Requires Playwright, yt-dlp, ffmpeg and rustc. Uses only loopback media."""

import json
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
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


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
        assert box["width"] == box["height"] == 28
        assert button.evaluate("b=>getComputedStyle(b).borderRadius") == "14px"

    def save(player, name, data):
        hover(player)
        button.click()
        chrome.wait_for_function(
            "n=>state.downloads.some(d=>d.filename===n && d.status==='complete')",
            arg=name,
        )
        assert (root / name).read_bytes() == data
        preparing.wait_for(state="hidden")
        assert content.url == origin
        chrome.evaluate("closeDownloadPanel()")
        print(name, "saved intact", flush=True)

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
        preparing.evaluate("el=>getComputedStyle(el,'::before').animationName")
        == "none"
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
    chrome.wait_for_function(
        "state.downloads.some(d=>d.filename==='sample.webm' && d.status==='complete')"
    )
    preparing.wait_for(state="hidden")
    assert (root / "sample.webm").read_bytes() == server.video
    chrome.evaluate("closeDownloadPanel()")
    chrome.emulate_media(reduced_motion="no-preference")
    print("Immediate feedback, delayed handoff and error state passed", flush=True)
    save(audio, "tone.wav", server.audio)
    assert (
        chrome.evaluate("state.downloads.find(d=>d.filename==='tone.wav').url")
        == server.cdn + "/tone.wav"
    )
    assert "temporary" not in (root / "tone.wav:Zone.Identifier").read_text()
    with sqlite3.connect(root / "neura.db") as db:
        assert (
            db.execute(
                "SELECT url FROM downloads WHERE filename='tone.wav'"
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
        chrome.wait_for_function(
            "n=>state.downloads.some(d=>d.filename===n && d.status==='complete')",
            arg=name,
        )
        assert (root / name).read_bytes() == data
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
            e["scriptId"] == script
            for target in ["window", "document"]
            for e in cdp.send(
                "DOMDebugger.getEventListeners", {"objectId": obj(target)}
            )["listeners"]
        )

    initial = listeners()
    assert initial > 0
    for enabled in (False, True):
        chrome.evaluate("openSettings('general')")
        chrome.locator("#toggle-media-download-button").click()
        chrome.wait_for_function(
            "v=>state.settings.downloads.media_download_button===v", arg=enabled
        )
        chrome.evaluate("closeSettings()")
        content.wait_for_function("v=>!!window.__ventusDownloadMedia===v", arg=enabled)
        assert chrome.locator("#dl-media-btn").evaluate("b=>b.hidden") != enabled
        if not enabled:
            assert listeners() == 0
            content.evaluate("lookups.hits = lookups.resources = 0")
            content.mouse.move(10, 10)
            content.mouse.move(310, 100, steps=24)
            chrome.wait_for_timeout(150)
            assert content.evaluate("lookups") == {"hits": 0, "resources": 0}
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
            assert json.loads(saved)["downloads"]["media_download_button"] == enabled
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
    assert (root / "video.webm").read_bytes() == server.video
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
    chrome.wait_for_function(
        "state.downloads.some(d=>d.filename==='video.mp4' && d.status==='complete')",
        timeout=45000,
    )
    preparing.wait_for(state="hidden")
    probe = json.loads(
        subprocess.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-show_format",
                "-show_streams",
                "-of",
                "json",
                str(root / "video.mp4"),
            ]
        )
    )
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
    result = subprocess.check_output(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "json",
            path,
        ]
    )
    assert {s["codec_name"] for s in json.loads(result)["streams"]} == {"h264", "mp3"}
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
    print("File-backed blob saved intact", flush=True)


def run(root, server, pw):
    with sqlite3.connect(root / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        settings = {
            "downloads": {"default_folder": str(root), "ask_where_to_save": False}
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
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}",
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
        exercise(
            chrome,
            root,
            f"http://127.0.0.1:{server.server_port}/",
            server,
            folder / "args.txt",
        )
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
        server.image = subprocess.check_output(
            [
                "ffmpeg",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=32x32",
                "-frames:v",
                "1",
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "-",
            ]
        )
        for source, name in [
            ("color=c=blue:s=320x160", "sample.webm"),
            ("sine=frequency=440", "tone.wav"),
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
