"""VentusLegacy.exe against IE-era page patterns, without starting Ventus.

Run after `cargo build`: python scripts/test-legacy-helper.py
"""

import base64
import ctypes as c
from ctypes import wintypes as w
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import threading
import time
import tkinter as tk

EXE = Path(__file__).resolve().parents[1] / "target/debug/VentusLegacy.exe"
LATER = "setTimeout(function(){%s},300)"
PAGES = {
    # Old login buttons are javascript: links.
    "/jslink": "<a id=a href=\"javascript:document.title='jslink ok'\">Login</a>"
    "<script>" + LATER % "document.getElementById('a').click()" + "</script>",
    "/frames": "<iframe src=\"javascript:''\"></iframe><iframe src='/inner'></iframe>",
    "/inner": "<script>parent.document.title='frames ok'</script>",
    # Login opens the app in a pop-up, then closes itself.
    "/popup": "<script>" + LATER % "window.open('/main','app');window.close()" + "</script>",
    "/main": "<script>document.title='main ok'</script>",
    "/close": "<script>" + LATER % "window.close();document.title='close ok'" + "</script>",
    "/outside": "<script>" + LATER % "location.href='http://127.0.0.1:1/'" + "</script>",
    "/alert": "<script>" + LATER % "alert(1)" + "</script>",
}


class Page(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = f"<html><head><title>start</title></head><body>{PAGES[self.path]}</body></html>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        self.wfile.write(body.encode())


def dialogs(pid):
    found = []

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def visit(hwnd, _):
        owner = w.DWORD()
        c.windll.user32.GetWindowThreadProcessId(hwnd, c.byref(owner))
        name = c.create_unicode_buffer(64)
        c.windll.user32.GetClassNameW(hwnd, name, 64)
        if owner.value == pid and name.value == "#32770" and c.windll.user32.IsWindowVisible(hwnd):
            found.append(hwnd)
        return True

    c.windll.user32.EnumWindows(visit, 0)
    return found


def run(root, parent, url, then=None):
    proc = subprocess.Popen([EXE, str(parent)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    proc.stdin.write(base64.b64encode(url.encode()).decode() + "\n0 0 640 400\n")
    proc.stdin.flush()
    titles = []
    threading.Thread(
        target=lambda: [
            titles.append(base64.b64decode(l.split(" ")[3]).decode())
            for l in proc.stdout
            if l.startswith("VENTUS_LEGACY P ")
        ],
        daemon=True,
    ).start()

    def pump(seconds):
        # The helper's window is a child of ours, so this thread must keep pumping.
        end = time.time() + seconds
        while time.time() < end and proc.poll() is None:
            root.update()
            time.sleep(0.03)

    pump(3)
    if then:
        proc.stdin.write(then + "\n")
        proc.stdin.flush()
        pump(2)
    result = proc.poll(), titles, dialogs(proc.pid)
    proc.kill()
    return result


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    root = tk.Tk()
    root.update()
    c.windll.user32.ShowWindow(root.winfo_id(), 0)
    parent = c.windll.user32.GetParent(root.winfo_id())
    base = f"http://127.0.0.1:{server.server_port}"

    def check(path, title, then=None, dialog=False):
        code, titles, shown = run(root, parent, base + path, then)
        assert code is None, (path, "helper exited", code)
        assert title in titles, (path, titles)
        assert bool(shown) == dialog, (path, "dialogs", shown)
        print("ok", path, flush=True)

    check("/jslink", "jslink ok")
    check("/frames", "frames ok")
    check("/popup", "main ok")
    # No "close this window?" prompt, and the page still works afterwards.
    code, titles, shown = run(root, parent, base + "/close", "reload")
    assert code is None and not shown and titles.count("close ok") == 2, (code, titles, shown)
    print("ok /close", flush=True)
    check("/outside", "start")
    check("/alert", "start", dialog=True)
    server.shutdown()


if __name__ == "__main__":
    main()
