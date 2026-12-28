"""Run with Python + websocket-client against the debug WebView2 build."""
import ctypes
import json
import os
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import urlopen

import websocket


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        self.wfile.write(b"""<body><div id="call">Meeting<video style="border-radius:18px;display:block;width:95%;background:black" muted autoplay></video></div><script>
        const tile = document.getElementById('call');
        const video = tile.querySelector('video');
        const canvas = document.createElement('canvas');
        const ctx = canvas.getContext('2d');
        video.srcObject = canvas.captureStream(30);
        window.color = 'teal';
        function draw() {
          ctx.fillStyle = window.color;
          ctx.fillRect(0, 0, canvas.width, canvas.height);
          ctx.fillStyle = 'white';
          ctx.fillText(String(performance.now()), 10, 30);
        }
        draw();
        window.events = [];
        window.probes = [];
        const canEnter = window.__neuraCanAutoPip;
        window.__neuraCanAutoPip = () => {
          const eligible = canEnter();
          probes.push([eligible, document.hidden, navigator.userActivation.isActive]);
          return eligible;
        };
        const frame = window.requestAnimationFrame.bind(window);
        navigator.mediaSession.playbackState = 'playing';
        window.openCall = async (details) => {
          if (details) window.reason = details.reason;
          events.push('request');
          try {
            const pip = await documentPictureInPicture.requestWindow({width:320,height:240});
            events.push('resolved');
            pip.addEventListener('pagehide', () => {
              document.body.append(tile);
              events.push(pip.closed ? 'closed' : 'returned');
            }, {once:true});
            // Render from the conferencing app's scheduler, after the popup opens.
            await new Promise(done => pip.setTimeout(done, 350));
            cancelAnimationFrame(frame(() => events.push('unexpected')));
            await new Promise(done => frame(() => frame(done)));
            if (pip.closed) return;
            events.push('render');
            pip.document.body.append(tile);
            video.play().catch(e => events.push(String(e)));
            pip.requestAnimationFrame(function paint() {
              draw();
              pip.requestAnimationFrame(paint);
            });
          } catch (err) { events.push(String(err)); }
        };
        navigator.mediaSession.setActionHandler('enterpictureinpicture', openCall);
        </script>""")


def wait(check):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        try:
            result = check()
            if result:
                return result
        except OSError:
            pass
        time.sleep(.1)
    raise AssertionError(f"Timed out waiting for {check}")


def page(port, prefix, title=None, popup=False):
    def find():
        with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as response:
            for p in json.load(response):
                if p["type"] != "page" or not p["url"].startswith(prefix) or (title and p["title"] != title):
                    continue
                if popup:
                    with closing(websocket.create_connection(p["webSocketDebuggerUrl"], suppress_origin=True, timeout=5)) as probe:
                        probe.send(json.dumps(dict(id=1, method="Runtime.evaluate", params=dict(expression="!!window.__popup"))))
                        if not json.loads(probe.recv())["result"]["result"].get("value"):
                            continue
                return p

    ws = websocket.create_connection(wait(find)["webSocketDebuggerUrl"], suppress_origin=True, timeout=5)

    def evaluate(expression):
        ws.send(json.dumps(dict(id=1, method="Runtime.evaluate", params=dict(
            expression=expression, returnByValue=True, userGesture=expression == 'void openCall()'))))
        while True:
            reply = json.loads(ws.recv())
            if reply.get("id") == 1:
                assert "exceptionDetails" not in reply["result"], reply
                return reply["result"]["result"].get("value")

    return evaluate


def video_visible(pid, expected):
    # Sample only the center of this fixture's always-on-top window.
    from ctypes import wintypes as wt
    user = ctypes.windll.user32
    user.GetDC.restype = wt.HDC
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def visit(hwnd, _):
        owner = wt.DWORD()
        user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and user.IsWindowVisible(hwnd) and user.GetWindowLongW(hwnd, -20) & 8:
            rect = wt.RECT()
            user.GetClientRect(hwnd, ctypes.byref(rect))
            point = wt.POINT(rect.right // 2, rect.bottom // 2)
            user.ClientToScreen(hwnd, ctypes.byref(point))
            if user.GetAncestor(user.WindowFromPoint(point), 2) != hwnd:
                return True
            dc = user.GetDC(None)
            pixel = ctypes.windll.gdi32.GetPixel(wt.HDC(dc), point.x, point.y)
            user.ReleaseDC(None, wt.HDC(dc))
            found.append(tuple((pixel >> shift) & 255 for shift in (0, 8, 16)))
        return True

    user.EnumWindows(visit, 0)
    video_visible.last = found
    return any(all(abs(a - b) < 10 for a, b in zip(rgb, expected)) for rgb in found)


def exercise(port, url, pid):
    chrome = page(port, "")
    wait(lambda: chrome("!!window.__neura && !!state.active_tab_id"))
    opener = chrome("state.active_tab_id")
    chrome(f"send('Navigate', {{url:'{url}'}})")
    call = page(port, url)
    wait(lambda: call("!!window.openCall"))
    mounted = "documentPictureInPicture.window?.document.querySelector('#call')?.textContent === 'Meeting'"
    try:
        # First open while still on the call, then close with the native bar's X.
        call("void openCall()")
        wait(lambda: call(mounted))
        bar = page(port, "", popup=True)
        bar("document.getElementById('close').click()")
        wait(lambda: call("!documentPictureInPicture.window && !!document.querySelector('#call')"))
        assert call("events.at(-1)") == "closed", "The X destroyed the WebView before window.close()"
        call("events.length = 0")
        rounds = 10
        permission = f"state.settings.privacy.site_permissions['{url.rstrip('/')}']?.auto_pip"
        # The native video API does not go through NewWindowRequested. It must
        # receive the same preflight prompt, even if the handler returns void.
        call("""video.addEventListener('enterpictureinpicture', () => events.push('entered'));
        video.addEventListener('leavepictureinpicture', () => events.push('left'));
        navigator.mediaSession.setActionHandler('enterpictureinpicture', () => {
            events.push('video');
            video.requestPictureInPicture().catch(e => events.push(String(e)));
        })""")
        # A manual window close may return transient activation to the opener.
        wait(lambda: call("!navigator.userActivation.isActive"))
        chrome("send('NewTab')")
        prompt = page(port, "", "Automatic picture-in-picture")
        other = chrome("state.active_tab_id")
        assert call("events.length") == 0
        assert call("probes.at(-1)[2]") is False, "Probe granted user activation"
        chrome(f"send('SwitchTab', {{id:'{opener}'}})")
        wait(lambda: call("!document.hidden"))
        assert call("events.length") == 0
        chrome(f"send('SwitchTab', {{id:'{other}'}})")
        prompt = page(port, "", "Automatic picture-in-picture")
        assert call("events.length") == 0
        prompt("document.querySelector('[data-choice=once]').click()")
        wait(lambda: call("events.length > 1"))
        assert call("events") == ["video", "entered"]
        chrome(f"send('SwitchTab', {{id:'{opener}'}})")
        wait(lambda: call("!document.hidden && !document.pictureInPictureElement"))
        wait(lambda: call("events.includes('left')"))
        call("events.length = 0; navigator.mediaSession.setActionHandler('enterpictureinpicture', openCall)")
        for i in range(rounds):
            chrome(f"send('SwitchTab', {{id:'{other}'}})")
            if i < 2:
                prompt = page(port, "", "Automatic picture-in-picture")
                assert call("events.filter(e => e === 'request').length") == i, "Handler ran before consent"
                choice = "once" if i == 0 else "allow"
                prompt(f"document.querySelector('[data-choice={choice}]').click()")
            wait(lambda: call(mounted))
            assert call("documentPictureInPicture.window.document.querySelector('video') === video")
            if i:
                wait(lambda: chrome(permission) == "allow")
            else:
                assert chrome(permission) != "allow"
            # A frozen last frame can look like a successful reopen. Check a live change.
            call("window.color = 'teal'")
            wait(lambda: video_visible(pid, (0, 128, 128)))
            call("window.color = 'purple'")
            wait(lambda: video_visible(pid, (128, 0, 128)))
            other = chrome("state.active_tab_id")
            chrome(f"send('SwitchTab', {{id:'{opener}'}})")
            wait(lambda: call("!documentPictureInPicture.window && !!document.querySelector('#call')"))
            print("Round trip", i + 1, flush=True)
        assert call("events.filter(e => e === 'closed').length") == rounds
        assert call("events.filter(e => e === 'render').length") == rounds
        assert not call("events.includes('unexpected')")
        chrome(f"send('SwitchTab', {{id:'{other}'}})")
        wait(lambda: call("events.filter(e => e === 'request').length") > rounds)
        chrome(f"send('SwitchTab', {{id:'{opener}'}});send('SwitchTab', {{id:'{other}'}})")
        wait(lambda: call(mounted))
        time.sleep(.5)
        assert call(mounted), "Rapid return lost the PiP window"
        wait(lambda: video_visible(pid, (128, 0, 128)))
        chrome(f"send('SwitchTab', {{id:'{opener}'}})")
        wait(lambda: call("!documentPictureInPicture.window && !!document.querySelector('#call')"))
        call("void openCall()")
        wait(lambda: call(mounted))
        for tab in (other, opener):
            chrome(f"send('SwitchTab', {{id:'{tab}'}})")
            wait(lambda: chrome(f"state.active_tab_id === '{tab}'"))
        time.sleep(.5)
        assert call(mounted), "Manual PiP must stay open"
        assert call("window.reason") == "contentoccluded"
        call("documentPictureInPicture.window.close()")
        wait(lambda: call("!documentPictureInPicture.window"))
        chrome("send('SetSitePermission', {origin:'" + url + "',permission:'auto_pip',value:'ask'})")
        wait(lambda: chrome(permission) != "allow")
        chrome(f"send('SwitchTab', {{id:'{other}'}})")
        prompt = page(port, "", "Automatic picture-in-picture")
        prompt("document.querySelector('[data-choice=block]').click()")
        wait(lambda: chrome(permission) == "block")
        chrome(f"send('SwitchTab', {{id:'{opener}'}})")
        wait(lambda: chrome(f"state.active_tab_id === '{opener}'") and call("!documentPictureInPicture.window"))
        before = call("events.length")
        chrome(f"send('SwitchTab', {{id:'{other}'}})")
        wait(lambda: chrome(f"state.active_tab_id === '{other}'"))
        time.sleep(.5)
        assert call("events.length") == before, "Blocked Auto-PiP invoked the site's handler"
        print("Rapid switching, manual PiP and site permissions passed")

        chrome(f"send('SwitchTab', {{id:'{opener}'}})")
        wait(lambda: call("!document.hidden"))
        call("void openCall()")
        wait(lambda: call(mounted))
        panel_url = url + "panel"
        chrome(f"send('AppPanelSelect', {{url:'{panel_url}'}})")
        panel = page(port, panel_url)
        wait(lambda: panel("!!window.openCall && !document.hidden"))
        panel("void openCall()")
        wait(lambda: panel(mounted))
        wait(lambda: call("events.at(-1) === 'closed' && !!document.querySelector('#call')"))
        chrome("send('AppPanelClose')")
        wait(lambda: panel("document.hidden"))
        panel("window.color = 'purple'")
        wait(lambda: video_visible(pid, (128, 0, 128)))
        bar = page(port, "", popup=True)
        bar("document.getElementById('ret').click()")
        wait(lambda: panel("!document.hidden && !documentPictureInPicture.window && !!document.querySelector('#call')"))
        print("Replacement, hidden panel playback and return to panel passed")
    except Exception:
        print(getattr(video_visible, 'last', []))
        print(call("""[events, probes, document.visibilityState, documentPictureInPicture.window?.document.visibilityState,
          video.readyState, video.paused, video.currentTime,video.srcObject.getTracks()[0].readyState,
          video.getVideoPlaybackQuality().totalVideoFrames, video.videoWidth, video.ownerDocument === document]"""))
        raise


if __name__ == "__main__":
    # ClientToScreen and GetPixel must agree on physical coordinates at non-100% DPI.
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as root, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with sqlite3.connect(Path(root) / "neura.db") as db:
            db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            db.execute("INSERT INTO settings VALUES ('onboarding_done', 'true')")
        db.close()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = dict(os.environ, VENTUS_DATA_DIR=root,
                   WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}")
        exe = Path(__file__).resolve().parents[1] / "target/debug/ventus.exe"
        proc = subprocess.Popen([exe, "--new-window"], env=env, cwd=root)
        try:
            exercise(port, f"http://127.0.0.1:{server.server_port}/", proc.pid)
        finally:
            proc.terminate()
            proc.wait()
            server.shutdown()
