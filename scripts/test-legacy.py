"""Real Windows WebView2 + MSHTML integration, disposable local profile only."""

import ctypes as c
from contextlib import contextmanager
from ctypes import wintypes as w
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
import winreg

from playwright.sync_api import sync_playwright
import psutil

EXE = Path(__file__).resolve().parents[1] / "target/debug/ventus.exe"
user = c.windll.user32
user.SetProcessDPIAware()
user.GetAncestor.restype = w.HWND
user.GetWindow.restype = w.HWND


@contextmanager
def restore_test_emulation():
    path = r"Software\Microsoft\Internet Explorer\Main\FeatureControl\FEATURE_BROWSER_EMULATION"
    name = "VentusLegacy.exe"

    def read():
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
                return winreg.QueryValueEx(key, name)
        except FileNotFoundError:
            return None

    original = read()
    try:
        yield
    finally:
        if original is None and read() == (11000, winreg.REG_DWORD):
            with winreg.OpenKey(
                winreg.HKEY_CURRENT_USER, path, 0, winreg.KEY_SET_VALUE
            ) as key:
                winreg.DeleteValue(key, name)


class Fixture(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except ConnectionResetError:
            pass  # The engine switch deliberately cancels open WebView connections.

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.seen.append(self.path)
        if self.path.startswith("/redir-outside"):
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{self.server.other}/frame-outside")
            self.end_headers()
            return
        title = "Next" if self.path.startswith("/next") else "Login"
        html = f"""<!doctype html><html><head>
        <title>WebView2</title></head><body style="margin:0">
        <div id="legacy" style="display:none">
        <form action="/next"><button style="width:300px;height:120px">Next</button>
        <input type="hidden" name="fixture" value="example"></form>
        <a style="display:block;height:60px" href="http://127.0.0.1:{self.server.other}/outside">Outside</a>
        <a style="display:block;height:45px" href="javascript:void(document.title='ScriptLink IE'+document.documentMode)">ScriptLink</a>
        <a style="display:block;height:45px" href="javascript:void(window.showModalDialog&&(document.title='ModalAttempt')&&window.showModalDialog('http://127.0.0.1:{self.server.other}/modal'))">ModalPopup</a>
        <a style="display:block;height:45px" href="javascript:void((function(){{var f=document.createElement('iframe');f.src='/redir-outside';document.body.appendChild(f);}})())">FrameRedir</a>
        <a style="display:block;height:45px" href="javascript:void(window.alert('Legacy test'))">Alert</a>
        <a style="display:block;height:45px" href="javascript:void(window.showModelessDialog&&(document.title='ModelessAttempt')&&window.showModelessDialog('http://127.0.0.1:{self.server.other}/modeless'))">ModelessPopup</a>
        <a style="display:block;height:45px" href="javascript:void(window.setTimeout(function(){{window.alert('Delayed test notice');}},2000))">DelayedAlert</a>
        </div>
        <script>
        if (document.documentMode) {{
          document.getElementById('legacy').style.display='block';
          document.title='{title} IE'+document.documentMode;
        }}
        </script></body></html>""".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(html)))
        self.end_headers()
        self.wfile.write(html)


def legacy_children(proc):
    found = []
    for p in psutil.Process(proc.pid).children():
        try:
            if p.name().lower() == "ventuslegacy.exe":
                found.append(p)
        except psutil.NoSuchProcess:
            pass  # A helper exiting while it is listed.
    return found


def keep_on_top(proc):
    # WebView2 stops rendering a covered window, which stalls Playwright waits and
    # clicks. Windows may open the test window behind the active app.
    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def top(hwnd, _):
        pid = w.DWORD()
        user.GetWindowThreadProcessId(hwnd, c.byref(pid))
        if pid.value == proc.pid and user.IsWindowVisible(hwnd):
            user.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x13)  # TOPMOST, no move/size/activate
        return True

    user.EnumWindows(top, 0)


def native_windows(proc):
    found = []

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def collect(hwnd, _):
        name = c.create_unicode_buffer(128)
        user.GetClassNameW(hwnd, name, len(name))
        if name.value == "Internet Explorer_Server":
            found.append(hwnd)
        return True

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def top(hwnd, _):
        pid = w.DWORD()
        user.GetWindowThreadProcessId(hwnd, c.byref(pid))
        if pid.value == proc.pid:
            user.EnumChildWindows(hwnd, collect, 0)
        return True

    user.EnumWindows(top, 0)
    return found


def bounds(hwnd):
    rect = w.RECT()
    assert user.GetWindowRect(hwnd, c.byref(rect))
    return rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top


def dialog_notice_visible(owner):
    found = False

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def inspect(hwnd, _):
        nonlocal found
        text = c.create_unicode_buffer(128)
        user.GetClassNameW(hwnd, text, len(text))
        if "STATIC" in text.value.upper() and user.IsWindowVisible(hwnd):
            user.GetWindowTextW(hwnd, text, len(text))
            found = text.value.startswith("Dialog blocked.")
        return not found

    user.EnumChildWindows(owner, inspect, 0)
    return found


def owned_popup(owner, helper):
    # GW_ENABLEDPOPUP returns just one window when several helpers show alerts.
    found = None

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def collect(hwnd, _):
        nonlocal found
        if user.IsWindowVisible(hwnd) and user.GetWindow(hwnd, 4) == owner:  # GW_OWNER
            pid = w.DWORD()
            user.GetWindowThreadProcessId(hwnd, c.byref(pid))
            if pid.value == helper.pid:
                found = hwnd
        return found is None

    user.EnumWindows(collect, 0)
    return found


def click(hwnd, x, y):
    assert user.IsWindowVisible(hwnd)
    pos = (y << 16) | x
    assert user.PostMessageW(hwnd, 0x201, 1, pos)
    assert user.PostMessageW(hwnd, 0x202, 0, pos)


def test_hit(hwnd, proc):
    # Walk this window's visible children in z-order and test their real clip
    # regions. Other desktop apps may obscure the test window.
    root = user.GetAncestor(hwnd, 2)
    pid = w.DWORD()
    user.GetWindowThreadProcessId(root, c.byref(pid))
    assert pid.value == proc.pid
    left, top, *_ = bounds(hwnd)
    gdi = c.windll.gdi32
    region = gdi.CreateRectRgn(0, 0, 0, 0)
    try:
        while root != hwnd:
            child = user.GetWindow(root, 5)  # GW_CHILD
            while child:
                x, y, width, height = bounds(child)
                px, py = left + 65 - x, top + 42 - y
                if (
                    user.IsWindowVisible(child)
                    and user.IsWindowEnabled(child)
                    and 0 <= px < width
                    and 0 <= py < height
                    and (
                        not user.GetWindowRgn(child, region)
                        or gdi.PtInRegion(region, px, py)
                    )
                ):
                    break
                child = user.GetWindow(child, 2)  # GW_HWNDNEXT
            assert child and (child == hwnd or user.IsChild(child, hwnd)), (child, hwnd)
            root = child
    finally:
        gdi.DeleteObject(region)


def test(page, proc, server, outside, root):
    url = f"http://127.0.0.1:{server.server_port}/login.jsp"
    page.set_default_timeout(12000)

    def wait(condition):
        until = time.monotonic() + 10
        while not condition():
            assert time.monotonic() < until, "Native window condition timed out"
            page.wait_for_timeout(100)

    def navigate():
        page.evaluate("url=>send('Navigate',{url})", url)

    def toggle():
        page.evaluate("openSettings('trust')")
        page.locator("#legacy-enable").click()
        page.locator("#dev-confirm-ok").click()

    def menu(selector):
        page.locator("#btn-more").click()
        page.locator(selector).click()

    def check_dialog_blocked(owner, y, title):
        assert not dialog_notice_visible(owner)
        click(native_windows(proc)[0], 25, y)
        page.wait_for_function("title => state.active_title === title", arg=title)
        wait(lambda: dialog_notice_visible(owner))
        assert not outside.seen
        assert user.IsWindowEnabled(owner)

    def open_alert(owner, *, hidden=False):
        wait(lambda: sum(bool(user.IsWindowVisible(h)) for h in native_windows(proc)) == 1)
        active = next(h for h in native_windows(proc) if user.IsWindowVisible(h))
        helper_pid = w.DWORD()
        user.GetWindowThreadProcessId(active, c.byref(helper_pid))
        assert user.IsWindowEnabled(owner)
        click(active, 25, 425 if hidden else 335)
        if hidden:
            page.evaluate("send('NewTab')")
            page.wait_for_function("!state.legacy_active")
            wait(lambda: not user.IsWindowVisible(active))
            assert user.IsWindowEnabled(owner), "Alert appeared before the tab was hidden"

        def alert_visible():
            popup = user.GetWindow(owner, 6)  # GW_ENABLEDPOPUP
            return (
                not user.IsWindowEnabled(owner)
                and popup and popup != owner and user.IsWindowVisible(popup)
            )

        wait(alert_visible)
        popup = user.GetWindow(owner, 6)
        popup_pid = w.DWORD()
        user.GetWindowThreadProcessId(popup, c.byref(popup_pid))
        assert popup_pid.value == helper_pid.value and user.GetWindow(popup, 4) == owner
        return popup

    def dismiss_alert(hwnd):
        assert user.PostMessageW(hwnd, 0x0010, 0, 0)  # WM_CLOSE
        wait(lambda: not user.IsWindow(hwnd))

    def crash_helper(helper, tab_id):
        helper.kill()
        # Installed helpers have no per-tab directory. Wait for Ventus to
        # process this specific tab's exit in both installed and portable builds.
        page.wait_for_function(
            "id => state.tabs.some(t => t.id === id && t.url.includes('-1001'))",
            arg=tab_id,
            polling=100,
        )

    page.wait_for_function("window.__neura && state.trust")
    navigate()
    page.wait_for_function(
        "state.active_title==='WebView2' && !state.is_loading", timeout=55000
    )
    assert not page.evaluate("state.trust.legacy_enabled")
    assert not legacy_children(proc) and not list(root.glob("legacy-*"))
    assert page.locator("#more-legacy").is_hidden()
    page.evaluate(
        "send('LegacyMode',{tab_id:state.active_tab_id,url:state.active_url,enabled:true})"
    )
    page.wait_for_timeout(300)
    assert not legacy_children(proc)
    print("Default WebView2 and disabled gate passed", flush=True)
    toggle()
    page.wait_for_function("state.trust.legacy_enabled")
    page.evaluate("closeSettings()")
    menu("#more-legacy")
    page.locator("#dev-confirm-cancel").click()
    assert not legacy_children(proc)
    menu("#more-legacy")
    page.locator("#dev-confirm-ok").click()
    page.wait_for_function("state.legacy_active && state.active_title==='Login IE11'")
    wait(lambda: len(native_windows(proc)) == 1)
    hwnd = native_windows(proc)[0]
    wait(lambda: user.IsWindowVisible(hwnd))
    pos = bounds(hwnd)
    print("Embedded IE11 document", pos, flush=True)
    assert pos[2] > 300 and pos[3] > 200
    assert len(legacy_children(proc)) == 1
    page.wait_for_timeout(450)
    test_hit(hwnd, proc)
    page.evaluate("send('ToggleAiSidebar')")
    wait(lambda: bounds(hwnd)[2] < pos[2] - 100)
    page.evaluate("send('ToggleAiSidebar')")
    wait(lambda: bounds(hwnd) == pos)
    print("Native hit testing and resizing passed", flush=True)
    assert not any(p.url == url for p in page.context.pages)
    tab = page.evaluate("state.active_tab_id")
    click(hwnd, 65, 42)
    page.wait_for_function("state.active_title==='Next IE11' && state.can_go_back")
    assert "/next?fixture=example" in server.seen
    page.locator("#btn-back").click()
    page.wait_for_function("state.active_title==='Login IE11' && state.can_go_fwd")
    page.locator("#btn-forward").click()
    page.wait_for_function("state.active_title==='Next IE11'")
    count = server.seen.count("/next?fixture=example")
    page.locator("#btn-reload").click()
    wait(lambda: server.seen.count("/next?fixture=example") > count)
    page.wait_for_timeout(450)
    print("Native form navigation, back, forward and reload passed", flush=True)
    click(native_windows(proc)[0], 25, 150)
    page.wait_for_timeout(750)
    assert not outside.seen
    click(native_windows(proc)[0], 25, 200)
    page.wait_for_function("state.active_title==='ScriptLink IE11'")
    owner = user.GetAncestor(hwnd, 2)  # GA_ROOT
    check_dialog_blocked(owner, 245, "ModalAttempt")
    print("Cross-origin block, javascript: links and showModalDialog block passed", flush=True)
    page.evaluate("openSettings('trust')")
    wait(lambda: not user.IsWindowVisible(hwnd))
    page.evaluate("closeSettings()")
    wait(lambda: user.IsWindowVisible(hwnd))
    page.evaluate("send('NewTab')")
    page.wait_for_function("!state.legacy_active")
    wait(lambda: not user.IsWindowVisible(hwnd))
    page.evaluate("id=>send('SwitchTab',{id})", tab)
    wait(lambda: user.IsWindowVisible(hwnd))
    menu("#more-legacy-save")
    page.locator("#dev-confirm-ok").click()
    page.wait_for_function("state.trust.legacy.length===1")
    page.locator("#legacy-badge").click()
    page.wait_for_function("!state.legacy_active && state.active_title==='WebView2'")
    wait(lambda: not legacy_children(proc))
    wait(lambda: not list(root.glob("legacy-*")))
    navigate()
    page.wait_for_function("state.legacy_active && state.active_title==='Login IE11'")
    print("Overlay, tab switch, exact origin and renderer switching passed", flush=True)
    check_dialog_blocked(owner, 380, "ModelessAttempt")
    print("showModelessDialog block passed", flush=True)
    workspace = page.evaluate("state.active_workspace_id")
    first = legacy_children(proc)[0]
    page.evaluate("send('NewTab')")
    page.wait_for_function("!state.legacy_active")
    navigate()
    page.wait_for_function("state.legacy_active && state.active_title==='Login IE11'")
    wait(lambda: len(legacy_children(proc)) == 2)
    wait(lambda: sum(bool(user.IsWindowVisible(h)) for h in native_windows(proc)) == 1)
    page.evaluate("send('CloseTab',{id:state.active_tab_id})")
    wait(lambda: legacy_children(proc) == [first])
    page.evaluate("send('NewWorkspace',{name:'Private',is_incognito:true})")
    page.wait_for_function("isIncognitoWorkspace()")
    navigate()
    page.wait_for_function("state.active_title==='WebView2'", timeout=55000)
    assert page.locator("#more-legacy").is_hidden()
    page.evaluate(
        "send('LegacyMode',{tab_id:state.active_tab_id,url:state.active_url,enabled:true})"
    )
    page.wait_for_timeout(300)
    assert legacy_children(proc) == [first]
    assert not any(user.IsWindowVisible(h) for h in native_windows(proc))
    page.evaluate("id=>send('SwitchWorkspace',{id})", workspace)
    page.evaluate("id=>send('SwitchTab',{id})", tab)
    page.wait_for_function("state.legacy_active")
    restored = native_windows(proc)[0]
    wait(lambda: user.IsWindowVisible(restored))
    print("Separate tabs, close and private workspace isolation passed", flush=True)
    click(restored, 25, 290)
    page.wait_for_function("!state.legacy_active && state.active_url.includes('-1001')")
    wait(lambda: not legacy_children(proc))
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    print("Subframe cross-origin 3xx redirect termination passed", flush=True)
    background = legacy_children(proc)[0]
    background_tab = page.evaluate("state.active_tab_id")
    page.evaluate("send('NewTab')")
    page.wait_for_function("!state.legacy_active")
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    wait(lambda: len(legacy_children(proc)) == 2)
    alert = open_alert(owner)
    crash_helper(background, background_tab)
    assert user.IsWindowVisible(alert) and not user.IsWindowEnabled(owner)
    # Dispatch through chrome because the modal intentionally disables pointer input.
    page.evaluate("switchLegacy(false)")
    page.wait_for_function("!state.legacy_active && state.active_title==='WebView2'")
    wait(lambda: not legacy_children(proc))
    assert user.IsWindowEnabled(owner) and not user.IsWindowVisible(alert)
    print("Background helper crash and modal owner exit passed", flush=True)
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    alert = open_alert(owner)
    crash_helper(legacy_children(proc)[0], page.evaluate("state.active_tab_id"))
    assert not page.evaluate("state.legacy_active")
    wait(lambda: user.IsWindowEnabled(owner) and not user.IsWindowVisible(alert))
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    hidden_host = legacy_children(proc)[0]
    hidden_tab = page.evaluate("state.active_tab_id")
    alert = open_alert(owner, hidden=True)
    crash_helper(hidden_host, hidden_tab)
    wait(lambda: not list(root.glob("legacy-*")))
    wait(lambda: user.IsWindowEnabled(owner) and not user.IsWindowVisible(alert))
    assert page.evaluate("state.active_url === 'neura://newtab'")
    print("Hidden Legacy alert owner crash restored browser input", flush=True)
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    foreground = legacy_children(proc)[0]
    foreground_tab = page.evaluate("state.active_tab_id")
    dismiss_alert(open_alert(owner))
    wait(lambda: user.IsWindowEnabled(owner))
    assert legacy_children(proc) == [foreground]

    # Warm up both tabs before scheduling the delayed alert. The first helper
    # disables Ventus, then the second opens its alert on an already disabled owner.
    page.evaluate("send('NewTab')")
    page.wait_for_function("!state.legacy_active")
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    wait(lambda: len(legacy_children(proc)) == 2)
    background = next(p for p in legacy_children(proc) if p != foreground)
    delayed = next(h for h in native_windows(proc) if user.IsWindowVisible(h))
    click(delayed, 25, 425)
    page.evaluate("id=>send('SwitchTab',{id})", foreground_tab)
    wait(lambda: not user.IsWindowVisible(delayed))
    first_alert = open_alert(owner)
    wait(lambda: owned_popup(owner, background))
    second_alert = owned_popup(owner, background)
    assert owned_popup(owner, foreground) == first_alert
    crash_helper(foreground, foreground_tab)
    assert not user.IsWindowEnabled(owner) and user.IsWindowVisible(second_alert)
    dismiss_alert(second_alert)
    wait(lambda: user.IsWindowEnabled(owner))
    assert legacy_children(proc) == [background]
    print("Normal dismissal and overlapping Legacy alert recovery passed", flush=True)
    navigate()
    page.wait_for_function("state.active_title==='Login IE11'")
    toggle()
    page.wait_for_function(
        "!state.legacy_active && !state.trust.legacy_enabled && !state.trust.legacy.length"
    )
    wait(lambda: not legacy_children(proc))
    page.evaluate("closeSettings()")
    navigate()
    page.wait_for_function("state.active_title==='WebView2'")
    print("Renderer failure, disable and normal recovery passed", flush=True)
    toggle()
    page.wait_for_function("state.trust.legacy_enabled")
    page.locator("#legacy-current").click()
    page.locator("#dev-confirm-ok").click()
    page.wait_for_function("state.active_title==='Login IE11'")
    child = legacy_children(proc)[0]
    page.evaluate("send('WindowClose')")
    proc.wait(timeout=25)
    child.wait(timeout=5)
    assert not list(root.glob("legacy-*"))
    print("Normal shutdown removed the legacy process and helper file", flush=True)


def run(pw, root, server, outside):
    with sqlite3.connect(root / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.execute("INSERT INTO settings VALUES ('onboarding_done','true')")
    db.close()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        VENTUS_DATA_DIR=str(root),
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}",
    )
    proc = subprocess.Popen([EXE, "--new-window"], env=env)
    try:
        for _ in range(200):
            time.sleep(0.25)
            assert proc.poll() is None
            try:
                browser = pw.chromium.connect_over_cdp(
                    f"http://127.0.0.1:{port}", timeout=1500
                )
                break
            except Exception:
                pass
        else:
            raise AssertionError("Debug WebView2 unavailable")
        page = browser.contexts[0].pages[0]
        keep_on_top(proc)
        page.on("pageerror", lambda err: print(str(err)[:200]))
        try:
            test(page, proc, server, outside, root)
        except Exception:
            print(
                (root / "ventus.log").read_text(encoding="utf8", errors="replace")[
                    -1800:
                ]
            )
            if not page.is_closed():
                print(
                    "State",
                    page.evaluate(
                        "[state.active_url,state.active_title,state.legacy_active,state.trust.legacy_enabled]"
                    ),
                )
            print(
                "Requests",
                server.seen,
                outside.seen,
                "Hosts",
                legacy_children(proc),
                native_windows(proc),
            )
            raise
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=10)


if __name__ == "__main__":
    with (
        restore_test_emulation(),
        tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile,
        sync_playwright() as playwright,
        ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as local,
        ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as other,
    ):
        for srv in (local, other):
            srv.seen = []
            srv.other = other.server_port
            threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            run(playwright, Path(profile), local, other)
        finally:
            local.shutdown()
            other.shutdown()
