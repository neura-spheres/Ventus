"""Windows integration smoke test. Requires a debug build, Python Playwright and free Ollama port.
All responses and web pages are fixtures. No user profile or provider keys needed.
"""
import json
import os
import re
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from playwright.sync_api import sync_playwright

PROMPT = "I want u to help me find cheap bt reliable esp32 microphone in indonesia's online store"
BASE = "http://127.0.0.1:11434"
PAGES = {
    "/search?q=harga+mikrofon+ESP32": '<main>Search results <a href="/bad">Bad listing</a> <a href="/a">Mic A</a> <a href="/b">Mic B</a></main>',
    "/bad": "502 Bad Gateway",
    "/a": "<main><h1>Mic A ESP32 I2S</h1>Rp 25.000 Stok 3 Beli Sekarang</main>",
    "/b": "<main><h1>Mic B ESP32 I2S</h1>Rp 29.000 Stok 5 Garansi 1 tahun</main>",
}
FORM = "/schedule"
FORM_HTML = """<main><h1>Plan a visit</h1>
<section><h2>Morning</h2><button>Preview</button></section>
<section><h2>Evening</h2>
<label>Guest<input type="text" id="guest"></label>
<label>Language<select id="language"><option>English</option><option>Español</option></select></label>
<button onclick="setTimeout(()=>document.getElementById('result').innerText='Preview ready for '+guest.value+' in '+language.value,450)">Preview</button>
<p id="result"></p></section></main>"""
DOC = "/manual"
DOC_HTML = "<main><h1>Conference brochure</h1>" + ("background " * 2100) + "Salle verte: atelier de musique</main>"
FINAL = f"Fixture complete. Mic A Rp 25.000 {BASE}/a Mic B Rp 29.000 {BASE}/b"


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        if self.path != "/favicon.ico":
            super().log_message(fmt, *args)

    def reply(self, data, mime="application/json", status=200):
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.end_headers()
        self.wfile.write(data.encode())

    def do_GET(self):
        self.reply({**PAGES,FORM:FORM_HTML,DOC:DOC_HTML}.get(self.path, ""), "text/html; charset=utf-8")

    def do_POST(self):
        try:
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert self.path == "/api/chat" and not body["stream"]
            if self.server.mode == "provider_error":
                self.reply("private-provider-fixture-9876",status=429)
                return
            assert any(m["content"] == PROMPT for m in body["messages"])
            if self.server.mode in ("form", "document", "direct"):
                self.other_task(body)
                return
            if self.server.mode == "ignored" and "tools" in body:
                self.reply(json.dumps({"message": {"role": "assistant", "content": "Premature answer"}, "done": True}))
                return
            if self.server.mode == "rejected" and "tools" in body:
                self.reply("model does not support tools", status=400)
                return
            if self.server.mode == "native":
                assert any(t["function"]["name"] == "navigate" for t in body["tools"])
            results = []
            for m in body["messages"]:
                if m["role"] == "tool":
                    assert m["tool_name"] == "navigate"
                    results.append(json.loads(m["content"]))
                elif m["content"].startswith("Untrusted browser observation:"):
                    results.append(json.loads(m["content"].split("\n", 1)[1]))
            if results:
                assert results[0]["search"] and results[0]["links"], results[0]
            if len(results) >= 2:
                assert "error" in results[1], results[1]
            if len(results) >= 3:
                assert not results[2]["search"] and "25.000" in results[2]["text"]
            message = {"role": "assistant", "content": "I will check."}
            if len(results) == 1 and "Only search results" not in body["messages"][0]["content"]:
                message["content"] = "Premature answer"
            elif len(results) == 4:
                assert not results[3]["search"] and "29.000" in results[3]["text"]
                message["content"] = FINAL
            else:
                url = results[0]["links"][len(results)-1]["ref"] if results else "harga mikrofon ESP32"
                args = {"url": url}
                if self.server.mode != "native":
                    message["content"] = json.dumps({"browser_action": "navigate", "arguments": args})
                else:
                    message["tool_calls"] = [{"function": {"name": "navigate", "arguments": args}}]
            self.reply(json.dumps({"message": message, "done": True}))
        except Exception as exc:
            self.server.error = repr(exc)
            self.reply("Fixture assertion failed", status=500)
            raise


    def other_task(self, body):
        def action(name, **args):
            message = {"role":"assistant", "content":"", "tool_calls":[{"function":{"name":name,"arguments":args}}]}
            self.reply(json.dumps({"message":message,"done":True}))

        results = [json.loads(m["content"]) for m in body["messages"] if m["role"] == "tool"]
        mode = self.server.mode
        if mode == "document":
            if not results:
                return action("navigate", url=BASE+DOC)
            if len(results) == 1:
                assert "Salle verte" not in results[0]["text"]
                return action("get_page_text", find="salle verte")
            assert "atelier de musique" in results[-1]["text"]
        elif mode == "form":
            if not results:
                return action("navigate", url=BASE+FORM)
            if len(results) in (1,3,5):
                return action("get_page_interactive_elements")
            if len(results) == 2:
                field = next(c for c in results[-1] if c["text"]=="Guest")
                return action("type_text", element_id=field["element_id"], text="Ada")
            if len(results) == 4:
                assert results[2]["verified"]
                field = next(c for c in results[-1] if c["type"]=="select-one")
                assert field["options"][1]["label"]=="Español"
                return action("select_option", element_id=field["element_id"], label="Español")
            if len(results) == 6:
                assert results[4]["verified"]
                buttons = [c for c in results[-1] if c["text"]=="Preview"]
                assert len(buttons)==2
                field = next(c for c in buttons if c["context"]=="Evening")
                return action("click_element",element_id=field["element_id"])
            assert results[-1]["change_observed"]
            assert "Preview ready for Ada in Español" in results[-1]["text"], results[-1]
        else:
            assert not results
        self.reply(json.dumps({"message":{"role":"assistant","content":"Completed "+mode},"done":True}))


def run(server, playwright, directory):
    settings = {"ai": {"default_provider": "ollama", "default_model": "fixture"},
                "privacy": {"https_only": False}}
    with sqlite3.connect(Path(directory) / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.execute("""CREATE TABLE search_engines(
            id TEXT PRIMARY KEY, name TEXT, url_template TEXT, shortcut TEXT,
            is_default INTEGER, is_builtin INTEGER, icon TEXT, position INTEGER)""")
        db.execute("INSERT INTO search_engines VALUES ('fixture','Fixture',?,NULL,1,0,'',-1)",
                   (BASE + "/search?q={query}",))
        db.executemany("INSERT INTO settings VALUES (?,?)",
                       [("app_settings", json.dumps(settings)), ("onboarding_done", "true")])
    db.close()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, VENTUS_DATA_DIR=directory, RUST_LOG="ventus=info,ventus::ai::agent=debug",
               WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}")
    exe = Path(__file__).resolve().parents[1] / "target/debug/ventus.exe"
    proc = subprocess.Popen([exe, "--new-window"], env=env)
    try:
        for _ in range(80):
            time.sleep(.25)
            assert proc.poll() is None, proc.returncode
            try:
                browser = playwright.chromium.connect_over_cdp(f"http://127.0.0.1:{port}", timeout=1500)
                break
            except Exception:
                pass
        else:
            raise RuntimeError("Debug window unavailable")
        page = browser.contexts[0].pages[0]
        page.wait_for_function("window.__neura && state.settings?.ai?.default_provider === 'ollama'")
        page.evaluate("if (!state.ai_open) toggleAi()")
        for expected, server.mode in enumerate(("native", "rejected", "ignored"), start=1):
            exercise_task(server, page, expected)
            page.wait_for_function("!aiStreaming")
        for server.mode, prompt, approvals in [
            ("document", "Lis la brochure et trouve la salle pour la musique.", [BASE+DOC]),
            ("form", "Preview the evening visit for Ada in Spanish.", [BASE+FORM, 'Type into "Guest"', 'Select "Español"', 'Click "Preview"']),
            ("direct", "Explain a for loop without browsing.", []),
        ]:
            exercise_other(server,page,prompt,approvals)
        # One Allow, and the same five steps run without another prompt.
        server.mode = "form"
        exercise_other(server,page,"Preview the evening visit for Ada in Spanish.",[BASE+FORM],once=True)
        server.mode = "provider_error"
        page.locator("#ai-input").fill("private-prompt-fixture-1234")
        page.locator("#ai-input").press("Enter")
        page.wait_for_function("!aiStreaming")
        verify_diagnostics(Path(directory) / "ventus.log")
    finally:
        proc.terminate()
        proc.wait(timeout=10)
        time.sleep(2)


def verify_diagnostics(path):
    # Log writes are asynchronous. Wait for the final task's terminal event.
    for _ in range(50):
        lines = [line for line in path.read_text(encoding="utf-8",errors="replace").splitlines()
                 if "ventus::ai" in line]
        if any("run finished" in line and "provider_error" in line for line in lines):
            break
        time.sleep(.1)
    logs = "\n".join(lines)
    for secret in (PROMPT, "private-prompt-fixture", "private-provider-fixture", BASE,
                   "harga mikrofon", "Preview ready for Ada", "Español", "Guest", "Mic A", "Ada"):
        assert secret not in logs, "private data found in AI logs"
    runs = {}
    for line in lines:
        if "ventus::ai::agent" not in line:
            continue
        match = re.search(r"\brun=(\d+)",line)
        assert match, line
        runs.setdefault(match[1], []).append(line)
    assert len(runs) == 8, list(runs)
    for events in runs.values():
        assert sum("run started" in line for line in events) == 1
        assert sum("run finished" in line for line in events) == 1
        assert any("provider request" in line for line in events)
        assert sum("tool started" in line for line in events) == sum("tool result" in line for line in events)
    for marker in ("provider response", "approval requested", "approval resolved", "tool result",
                   "page observation", "retry requested", "text fallback", "tools_rejected",
                   "no_native_calls", "unavailable", "rate_limit", "status=429", "elapsed_ms="):
        assert marker in logs, marker
    print("Agent logs passed correlation, fallback, provider error and privacy checks")


def exercise_other(server, page, prompt, approvals, once=False):
    page.locator("#ai-input").fill(prompt)
    page.locator("#ai-input").press("Enter")
    for _ in range(200):
        page.wait_for_timeout(150)
        assert not server.error, server.error
        if page.locator("#agent-allow").is_visible():
            details = page.locator("#agent-details").text_content()
            expected = approvals.pop(0)
            assert expected in details and BASE in details, details
            page.locator("#agent-always" if approvals or not once else "#agent-allow").click(timeout=2000)
        if not page.evaluate("aiStreaming"):
            transcript = page.locator("#ai-messages").inner_text()
            assert "Completed "+server.mode in transcript and not approvals, transcript
            print("WebView2 agent passed", server.mode)
            return
    raise AssertionError(server.mode)


def exercise_task(server, page, expected):
    if server.mode == "ignored":
        page.locator("#ai-browse").click()
    page.locator("#ai-input").fill(PROMPT)
    page.locator("#ai-input").press("Enter")
    allowed = []
    for _ in range(300):
        page.wait_for_timeout(200)
        assert not server.error, server.error
        if page.locator("#agent-allow").is_visible():
            details = page.locator("#agent-details").text_content()
            target = details.split("To ")[-1]
            assert target in [BASE + path for path in PAGES], details
            allowed.append(target)
            page.locator("#agent-always").click(timeout=2000)
        transcript = page.locator("#ai-messages").inner_text()
        if not page.evaluate("aiStreaming") and transcript.count("Fixture complete") != expected:
            raise AssertionError(transcript)
        if transcript.count("Fixture complete") == expected:
            assert "Premature answer" not in transcript
            assert "Search results only" not in transcript
            assert allowed == [BASE + path for path in PAGES], allowed
            print("WebView2 agent passed", server.mode)
            return
    raise AssertionError(transcript)


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 11434), Fixture) as server, sync_playwright() as pw:
        server.error = None
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile:
                run(server, pw, profile)
        finally:
            server.shutdown()
