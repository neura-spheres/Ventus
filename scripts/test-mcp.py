"""Windows integration test for outside control: a real MCP client and ventus-cli against a debug build.
Needs a debug build, Python with playwright, mcp, pillow and pywin32, and a free Ollama port. Uses a throwaway
profile and local pages only.
"""
import asyncio
import base64
import io
import json
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import tomllib
import time
from datetime import timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pywintypes
import win32cred
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import CancelledNotification, CancelledNotificationParams, ClientNotification, Implementation
from PIL import Image
from playwright.async_api import async_playwright

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target/debug/ventus.exe"
CLI = ROOT / "target/debug/ventus-cli.exe"
CREDENTIAL = "outside_control.ventus-test"
BASE = "http://127.0.0.1:11434"
HTML = """<title>Fixture</title><main><h1>Library card</h1><p>Opening hours: nine to five.</p>
<label>Guest<input type="text" id="guest"></label>
<button onclick="result.innerText='Card for '+guest.value">Create</button><p id="result"></p></main>"""


PLAY = """<title>Playground</title><main><h1>Playground</h1>
<canvas id="c" width="300" height="120" style="background:#cde;display:block"></canvas><p id="log">ready</p>
<div contenteditable="true" aria-label="Message" id="editor" style="border:1px solid">Dear all,</div>
<label>Name<input id="name"></label><label>Day<input type="date" id="day"></label>
<label for="city">City</label><select id="city"><option>Pick</option><option>Bandung</option></select>
<x-shop></x-shop>
<button onclick="log.innerText=confirm('Really?')?'Deleted':'Kept'">Delete all</button>
<form><input type="hidden" name="csrf" value="tok3n"><button type="button">Open</button><button type="button">Open</button>
<label for="cv">Your CV</label><input type="file" id="cv" onchange="log.innerText='Got '+files[0].name"></form>
<iframe style="height:40px;border:0" srcdoc="<body style='background:#fda;margin:0' onclick='i.focus()'><input id=i style='opacity:0' oninput='parent.document.getElementById(`log`).innerText=`Frame `+value'>"></iframe>
<div style="height:3000px"></div><button onclick="log.innerText='Bought'">Add to basket</button></main>
<script>const log=document.getElementById('log'),c=document.getElementById('c');let from;
c.onmousedown=e=>from=e.offsetX;
c.onmouseup=e=>log.innerText=(Math.abs(e.offsetX-from)>50?'dragged ':'spot ')+Math.round(e.offsetX)+','+Math.round(e.offsetY);
c.oncontextmenu=e=>{e.preventDefault();log.innerText='Own menu'};
console.error('Broken thing',{a:1});fetch('/data?token=abc123&x=1');
c.ondblclick=()=>log.innerText+=' twice';
document.getElementById('name').onkeydown=e=>{if(e.key==='Enter')setTimeout(()=>log.innerText='Entered '+e.target.value+e.isTrusted,1200)};
customElements.define('x-shop',class extends HTMLElement{connectedCallback(){
this.attachShadow({mode:'open'}).innerHTML='<button>Shadow deal</button>';
this.shadowRoot.querySelector('button').onclick=()=>log.innerText='Shadow works'}})</script>"""
SECRET = """<title>Pay</title><main><h1>Checkout</h1><form action="/paid"><input autocomplete="cc-number" value="4111" id="card">
<button>Pay now</button></form></main>"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, data, mime):
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.end_headers()
        self.wfile.write(data.encode())

    def do_GET(self):
        page = PLAY if "/play" in self.path else SECRET if "/pay" in self.path else HTML
        self.reply(page, "text/html; charset=utf-8")

    def do_POST(self):
        # The built-in assistant asks for one visit, then finishes.
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        message = {"role": "assistant", "content": "Built in done"}
        if not any(m["role"] == "tool" for m in body["messages"]):
            call = {"function": {"name": "navigate", "arguments": {"url": BASE + "/own"}}}
            message = {"role": "assistant", "content": "", "tool_calls": [call]}
        self.reply(json.dumps({"message": message, "done": True}), "application/json")


def stored_key():
    blob = win32cred.CredRead(CREDENTIAL, win32cred.CRED_TYPE_GENERIC)["CredentialBlob"]
    return blob.decode("utf-16-le")


async def cli(key, *args):
    env = dict(os.environ, VENTUS_KEY=key)
    proc = await asyncio.create_subprocess_exec(
        str(CLI), *args, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = await asyncio.wait_for(proc.communicate(), 40)
    return proc.returncode, (out + err).decode()


class Approver:
    """Answers the prompts in the AI sidebar and remembers what they asked."""

    def __init__(self, page):
        self.page = page

    async def during(self, call, *expected, button=None):
        task = asyncio.ensure_future(call)
        for wanted in expected:
            await self.page.wait_for_selector("#agent-allow", state="visible", timeout=15000)
            asked = await self.page.locator("#agent-question").text_content()
            assert wanted in asked, (wanted, asked)
            await self.page.locator(button or "#agent-allow").click()
            await self.page.wait_for_selector("#agent-review", state="hidden", timeout=5000)
        return await asyncio.wait_for(task, 40)


def text(result):
    return result.content[0].text


async def check(page):
    ask = Approver(page)
    bogus = "A" * 43
    assert (await cli("", "tabs"))[0] == 2
    assert (await cli(bogus, "tabs"))[0] == 2
    assert (await cli(bogus, "help"))[0] == 0
    assert not await page.evaluate("state.settings.ai.allow_outside_control")
    # "Once" would cover the whole session, and this part wants to see each prompt.
    await page.evaluate("setOutsideRule('ask','step')")
    print("off by default, nothing answers")

    await page.evaluate("send('OpenInNewTab', {url:'%s/start'})" % BASE)
    await page.wait_for_function("state.active_url?.endsWith('/start')")
    assert not await page.evaluate("state.ai_open")
    await page.evaluate("toggleOutsideControl()")
    for _ in range(40):
        await asyncio.sleep(.1)
        try:
            key = stored_key()
            break
        except pywintypes.error:
            pass
    await asyncio.sleep(.5)
    assert (await cli(bogus, "tabs"))[0] == 2

    # The prompt has to show even when Ventus has no AI provider of its own.
    await page.evaluate("send('AiModelChange', {provider:'openai', model:'gpt-4o'})")
    await page.evaluate("send('ToggleAiSidebar')")
    await page.wait_for_selector("#ai-sidebar.needs-access")
    refused = await ask.during(cli(key, "tabs"), "Let ventus-cli use Ventus?", button="#agent-deny")
    assert refused[0] == 1 and await page.locator("#ai-input-area").is_hidden()
    await page.evaluate("send('AiModelChange', {provider:'ollama', model:'fixture'})")
    await page.wait_for_selector("#ai-sidebar:not(.needs-access)")
    await page.evaluate("send('ToggleAiSidebar')")
    await page.wait_for_function("!state.ai_open")
    print("the prompt shows without an AI provider")

    # MCP client, first use, reading, typing, clicking.
    server = StdioServerParameters(command=str(CLI), args=["mcp"], env={"VENTUS_KEY": key})
    info = Implementation(name="fixture-app", version="1")
    async with stdio_client(server) as streams:
        async with ClientSession(*streams, client_info=info,
                                 read_timeout_seconds=timedelta(seconds=30)) as mcp:
            hello = await mcp.initialize()
            assert hello.serverInfo.name == "ventus" and hello.instructions
            tools = (await mcp.list_tools()).tools
            assert len(tools) == 35, len(tools)
            tabs = await ask.during(mcp.call_tool("list_tabs"), "Let fixture-app use Ventus?")
            assert not tabs.isError and "/start" in text(tabs), text(tabs)
            assert await page.evaluate("state.ai_open")
            assert "can use Ventus" in await page.locator("#agent-task").text_content()
            assert "nine to five" in text(await mcp.call_tool("get_page_text"))
            done = await ask.during(mcp.call_tool("navigate", {"url": BASE + "/form"}), "Open 127.0.0.1:11434?")
            assert "Library card" in text(done)
            fields = json.loads(text(await mcp.call_tool("get_page_interactive_elements")))
            guest = next(f for f in fields if f["text"] == "Guest")["element_id"]
            typed = await ask.during(mcp.call_tool("type_text", {"element_id": guest, "text": "Ada"}), "Fill in")
            assert not typed.isError, text(typed)
            fields = json.loads(text(await mcp.call_tool("get_page_interactive_elements")))
            create = next(f for f in fields if f["text"] == "Create")["element_id"]
            clicked = await ask.during(mcp.call_tool("click_element", {"element_id": create}), "Click")
            assert "Card for Ada" in text(clicked), text(clicked)
            print("MCP client read, visited, typed and clicked, each with its prompt")

            refused = await ask.during(mcp.call_tool("navigate", {"url": BASE + "/no"}), "Open", button="#agent-deny")
            assert refused.isError and "declined" in text(refused)
            assert await page.evaluate("state.active_url.endsWith('/form')")
            assert await page.locator("#agent-controls").is_hidden()
            print("declining stops the action and ends the permission")

            # The key page of another tab is only readable after the user agrees to that tab.
            await ask.during(mcp.call_tool("get_current_url"), "Let fixture-app")
            await page.evaluate("send('OpenInNewTab', {url:'%s/private'})" % BASE)
            await page.wait_for_function("state.active_url?.endsWith('/private')")
            other = await mcp.call_tool("get_page_text")
            assert other.isError and "another tab" in text(other), text(other)
            tab = next(t for t in json.loads(text(await mcp.call_tool("list_tabs"))) if t["active"])
            moved = await ask.during(mcp.call_tool("switch_tab", {"tab_id": tab["tab_id"]}), "Work in the")
            assert not moved.isError, text(moved)
            print("a tab the user moved to stays closed until they agree")

            await page.locator("#agent-stop").click()
            await page.wait_for_selector("#agent-controls", state="hidden")
            again = await ask.during(mcp.call_tool("list_tabs"), "Let fixture-app", button="#agent-deny")
            assert again.isError
            print("Stop takes the permission away")

    # An allowed app that goes away, cleanly or not, leaves no permission behind.
    for crash in (False, True):
        env = dict(os.environ, VENTUS_KEY=key)
        app = await asyncio.create_subprocess_exec(
            str(CLI), "mcp", env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        app.stdin.write(b'{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_tabs"}}\n')
        reply = await ask.during(app.stdout.readline(), "Let An app use Ventus?")
        assert b'"isError":false' in reply, reply
        assert await page.locator("#agent-controls").is_visible()
        app.kill() if crash else app.stdin.close()
        await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
        await app.wait()
    print("an app that quits or crashes loses its permission")

    # Two windows of one app share a name, never a permission.
    env = dict(os.environ, VENTUS_KEY=key)
    windows = [await asyncio.create_subprocess_exec(
        str(CLI), "mcp", env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) for _ in range(3)]
    ask_tabs = b'{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_tabs"}}\n'
    for app in windows[:2]:
        app.stdin.write(ask_tabs)
        assert b'"isError":false' in await ask.during(app.stdout.readline(), "Let An app use Ventus?")
    windows[2].stdin.close()
    await windows[2].wait()
    windows[1].stdin.write(ask_tabs)
    assert b'"isError":false' in await ask.during(windows[1].stdout.readline())
    for app in windows[:2]:
        app.stdin.close()
        await app.wait()
    await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
    print("a second window of the same app asks for itself")

    # An app that quits while its prompt is open takes the prompt along.
    env = dict(os.environ, VENTUS_KEY=key)
    proc = await asyncio.create_subprocess_exec(str(CLI), "tabs", env=env)
    await page.wait_for_selector("#agent-allow", state="visible")
    proc.kill()
    await proc.wait()
    await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
    print("a killed client withdraws its prompt")

    # CLI: one permission covers the next commands.
    code, out = await ask.during(cli(key, "tabs"), "Let ventus-cli use Ventus?")
    assert code == 0 and "/private" in out, out
    code, out = await cli(key, "read", "opening", "hours")
    assert code == 0 and "nine to five" in out, out
    code, out = await cli(key, "scan")
    guest = next(f for f in json.loads(out) if f["text"] == "Guest")["element_id"]
    code, out = await ask.during(cli(key, "type", guest, "Grace Hopper"), "Fill in")
    assert code == 0, out
    code, out = await ask.during(cli(key, "history", "fixture"), "Share matching history", button="#agent-deny")
    assert code == 1, out
    assert (await cli(key, "fly"))[0] == 2
    print("ventus-cli works, with exit codes 0, 1 and 2")

    await ask.during(cli(key, "tabs"), "Let ventus-cli")
    await page.evaluate("send('CloseTab', {id: state.active_tab_id})")
    await page.wait_for_function("!state.active_url?.endsWith('/private')")
    code, out = await ask.during(cli(key, "tabs"), "Let ventus-cli")
    assert code == 0 and "/private" not in out, out
    await page.evaluate("send('ToggleFullscreen')")
    await page.wait_for_function("document.getElementById('app').classList.contains('content-fullscreen')", polling=100)
    code, out = await cli(key, "open", BASE + "/full")
    assert code == 1 and "full screen" in out, out
    await asyncio.sleep(.6)  # Ventus ignores a second toggle right after the first.
    await page.evaluate("send('ToggleFullscreen')")
    await page.wait_for_function("!document.getElementById('app').classList.contains('content-fullscreen')", polling=100)
    code, out = await cli(key, "tabs")
    assert code == 0, out
    print("closing the allowed tab asks again, full screen explains itself")

    # The assistant in the sidebar still works and is never interrupted.
    await page.locator("#ai-input").fill("open the page")
    await page.evaluate("sendAiMessage(); pauseAgent()")
    await asyncio.sleep(1)
    code, out = await cli(key, "tabs")
    assert code == 1 and "assistant in Ventus is working" in out, out
    await page.evaluate("pauseAgent()")
    await page.wait_for_selector("#agent-allow", state="visible")
    code, out = await cli(key, "tabs")
    assert code == 1 and "assistant in Ventus is working" in out, out
    assert "Open 127.0.0.1" in await page.locator("#agent-question").text_content()
    await page.locator("#agent-allow").click()
    await page.wait_for_function("!aiStreaming")
    assert "Built in done" in await page.locator("#ai-messages").inner_text()
    print("built-in assistant finished while an outside app was turned away")

    # Incognito is out of reach, and the open tabs there are not listed.
    await page.evaluate("send('OpenIncognito')")
    await page.wait_for_function("isIncognitoWorkspace()")
    code, out = await cli(key, "tabs")
    assert code == 1 and "outside the current browser task" in out, out
    print("Incognito refused")

    old = key
    await page.evaluate("send('OutsideControl', {action:'new_key'})")
    for _ in range(40):
        await asyncio.sleep(.1)
        if (key := stored_key()) != old:
            break
    await asyncio.sleep(.5)
    assert (await cli(old, "tabs"))[0] == 2 and (await cli(key, "tabs"))[0] == 1
    bridge = await asyncio.create_subprocess_exec(
        str(CLI), "mcp", env=dict(os.environ, VENTUS_KEY=key), stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    await asyncio.sleep(1)
    assert bridge.returncode is None
    await page.evaluate("toggleOutsideControl()")
    await asyncio.wait_for(bridge.wait(), 5)
    assert (await cli(key, "tabs"))[0] == 2
    print("a new key locks out the old one, and switching off disconnects everyone")


async def check_tools(page):
    """Every tool that only outside apps have, after the user allowed everything."""
    ask = Approver(page)
    await page.evaluate("send('OpenInNewTab', {url:'%s/play'})" % BASE)
    await page.wait_for_function("state.active_url?.endsWith('/play')")
    await page.evaluate("toggleOutsideControl()")
    await asyncio.sleep(1)
    server = StdioServerParameters(command=str(CLI), args=["mcp"], env={"VENTUS_KEY": stored_key()})
    async with stdio_client(server) as streams:
        async with ClientSession(*streams, client_info=Implementation(name="power", version="1"),
                                 read_timeout_seconds=timedelta(seconds=30)) as mcp:
            await mcp.initialize()

            async def use(name, ok=True, **args):
                result = await mcp.call_tool(name, args)
                assert result.isError != ok, (name, text(result))
                try:
                    return json.loads(text(result))
                except ValueError:
                    return text(result)

            await ask.during(mcp.call_tool("get_current_url"), "Let power use Ventus?")
            assert "power controls Ventus" in await page.locator("#agent-task").text_content()

            async def seen(words):
                return (await use("wait_for", text=words, seconds=5))["done"]

            shot = await mcp.call_tool("screenshot", {})
            size, image = json.loads(text(shot)), shot.content[1]
            assert image.type == "image" and image.mimeType == "image/jpeg"
            data = base64.b64decode(image.data)
            assert data[:2] == b"\xff\xd8" and size["width"] <= 1280, size
            picture = Image.open(io.BytesIO(data)).convert("RGB")
            def area(colour):
                # Found by its colour, the way a model would by looking.
                spots = [(x, y) for x in range(0, picture.width, 4) for y in range(0, picture.height, 4)
                         if all(abs(a - b) < 6 for a, b in zip(picture.getpixel((x, y)), colour))]
                xs, ys = [p[0] for p in spots], [p[1] for p in spots]
                return min(xs), min(ys), max(xs), max(ys)

            left, top, right, bottom = area((0xcc, 0xdd, 0xee))
            middle = {"x": (left + right) / 2, "y": (top + bottom) / 2}
            got = await use("mouse", action="click", **middle)
            spot = next(l for l in got["text"].splitlines() if l.startswith("spot ")).split()[1].split(",")
            assert abs(int(spot[0]) - 150) < 8 and abs(int(spot[1]) - 60) < 8, spot
            await use("mouse", action="double_click", **middle)
            assert await seen("twice")
            await use("mouse", action="hover", **middle)
            await use("mouse", action="drag", x=left + 20, y=middle["y"], to_x=right - 20, to_y=middle["y"])
            assert await seen("dragged")
            await use("mouse", ok=False, action="click", x=99999, y=1)
            await use("mouse", action="right_click", **middle)
            assert await seen("Own menu")
            web = next(p for p in page.context.pages if p.url.endswith("/play"))
            pointer = "document.querySelector('html>[popover]')"
            assert "matrix" in await web.evaluate(f"getComputedStyle({pointer}).transform")
            assert "power" not in await web.evaluate(f"document.body.innerText + {pointer}.innerText")
            fx = area((0xff, 0xdd, 0xaa))
            await use("mouse", action="click", x=(fx[0] + fx[2]) / 2, y=(fx[1] + fx[3]) / 2)
            await use("type_keys", text="hello doc")
            assert await seen("Frame hello doc")
            part = {"x": left, "y": top, "width": 100, "height": 50}
            zoom = json.loads(text(await mcp.call_tool("screenshot", part)))
            assert zoom["width"] > 300, zoom
            await use("mouse", action="scroll", scroll_y=600, **middle)
            assert await web.evaluate("scrollY") > 100
            await web.evaluate("scrollTo(0,0)")
            print("screenshot and mouse hit the same spot")

            fields = {f["text"]: f["element_id"] for f in await use("get_page_interactive_elements")}
            assert "Shadow deal" in fields, fields
            await use("click_element", element_id=fields["Shadow deal"])
            assert await seen("Shadow works")
            await use("type_text", element_id=fields["Message"], text="see you at nine.")
            assert "Dear all,see you at nine." in (await use("get_page_text"))["text"].replace("\n", "")
            await use("press_key", key="End", find="Message")
            await use("type_keys", text=" Bye")
            assert await seen("nine. Bye")
            fields = {f["text"]: f["element_id"] for f in await use("get_page_interactive_elements")}
            filled = await use("fill_form", fields=[
                {"element_id": fields["Name"], "text": "Ada"}, {"element_id": fields["Day"], "text": "2027-01-31"},
                {"element_id": fields["City"], "option": "Bandung"}])
            assert filled["filled"] == 3
            fields = {f["text"]: f for f in await use("get_page_interactive_elements")}
            assert any(o["selected"] and o["label"] == "Bandung" for o in fields["City"]["options"])
            await use("press_key", key="Enter", element_id=fields["Name"]["element_id"])
            assert await seen("Entered Adatrue")
            await use("press_key", ok=False, key="Control+v")
            await use("wait_for", ok=False, text="never here", seconds=1)
            basket = (await use("find_elements", query="add basket"))[0]
            assert basket["text"] == "Add to basket"
            await use("click_element", element_id=basket["element_id"])
            assert await seen("Bought")
            done = await use("run_steps", steps=[
                {"tool": "type_text", "args": {"find": "Name", "text": "Bo"}},
                {"tool": "click_element", "args": {"find": "Shadow deal"}},
                {"tool": "wait_for", "args": {"text": "Shadow works"}},
                {"tool": "screenshot"}])
            assert len(done["results"]) == 4
            half = await use("run_steps", ok=False, steps=[
                {"tool": "click_element", "args": {"find": "Open"}},
                {"tool": "click_element", "args": {"find": "Add to basket"}}])
            assert len(half["results"]) == 1 and len(half["results"][0]["result"]["controls"]) == 2, half
            web.on("dialog", lambda dialog: None)  # Otherwise Playwright cancels it by itself.
            assert "Really?" in await use("click_element", ok=False, find="Delete all")
            assert "message box" in await use("get_page_text", ok=False)
            await use("handle_dialog", accept=True)
            assert await seen("Deleted")
            await use("handle_dialog", ok=False, accept=True)
            print("several steps in one call, controls by their words and message boxes work")

            code = await use("get_page_html")
            assert "Playground" in code["html"] and "tok3n" not in code["html"] and "customElements" not in code["html"]
            assert (await use("get_page_html", selector="#log"))["html"] == '<p id="log">Deleted</p>'
            lines = await use("read_console")
            assert any(l["level"] == "error" and "Broken thing" in l["text"] for l in lines), lines
            loaded = await use("list_requests", query="/data")
            assert loaded[0]["status"] == 200 and "abc123" not in loaded[0]["url"] and "x=1" in loaded[0]["url"], loaded
            with tempfile.TemporaryDirectory() as folder:
                (Path(folder) / "cv.txt").write_text("hi")
                await use("upload_file", path=str(Path(folder) / "cv.txt"))
                assert await seen("Got cv.txt")
            await use("upload_file", ok=False, path="//server/share/a.txt")
            helped = await ask.during(mcp.call_tool("ask_user", {"reason": "Enter the code"}), "power needs your help")
            assert not helped.isError
            print("page code, console, requests, uploads and asking for help work")
            await use("reload_page")
            assert await seen("ready")
            print("web components, editors, forms, keys, waiting, finding and reloading work")

            await use("add_bookmark")
            assert "/play" in json.dumps(await use("search_bookmarks", query="playground"))
            assert isinstance(await use("list_downloads"), list)
            await page.evaluate("send('NewWorkspace', {name:'Side'})")
            for _ in range(20):
                spaces = await use("list_workspaces")
                if len(spaces) == 2:
                    break
                await asyncio.sleep(.1)
            home = next(w for w in spaces if w["name"] != "Side")
            await use("switch_workspace", workspace_id=home["workspace_id"])
            opened = await use("new_tab", url=BASE + "/pay")
            assert "/pay" in opened["url"], opened
            tabs = await use("list_tabs")
            current = next(t for t in tabs if t["active"])
            assert "card number" in (await use("screenshot", ok=False))["error"]
            assert "4111" not in (await use("get_page_html"))["html"]
            button = (await use("find_elements", query="pay now"))[0]["element_id"]
            assert "sensitive" in (await use("click_element", ok=False, element_id=button))["error"]
            assert "sensitive" in (await use("press_key", ok=False, key="Enter", element_id=button))["error"]
            await use("close_tab", tab_id=current["tab_id"])
            assert "/pay" not in json.dumps(await use("list_tabs"))
            assert await page.locator("#agent-review").is_hidden()
            print("bookmarks, downloads, workspaces and tabs work, card forms stay closed")

            await page.evaluate("send('OpenIncognito')")
            await page.wait_for_function("isIncognitoWorkspace()")
            assert "outside the current" in await use("screenshot", ok=False)
            print("full freedom still stops at Incognito")
    await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)


async def check_connect(page):
    """The AI Apps settings page, against pretend apps inside the throwaway profile."""
    pc = PROFILE[0] / "ai-apps"
    for folder in (".claude", ".cursor", ".codex", "Roaming/Zed", "Local/Claude-Data/claude_x"):
        (pc / folder).mkdir(parents=True)
    (pc / ".cursor/mcp.json").write_text('{"mcpServers": {"other": {"url": "http://x"}}}')
    (pc / "Roaming/Zed/settings.json").write_text('// mine\n{"theme": "One",}')
    (pc / ".codex/config.toml").write_text('model = "x"\n')
    await page.evaluate("openSettings('aiapps')")
    await page.locator("#toggle-allow-outside-control").click()

    async def row(name, status):
        found = page.locator(".aiapps-row", has=page.get_by_text(name, exact=True))
        await found.get_by_text(status, exact=True).wait_for(timeout=5000)
        return found

    for name in ("Claude Code", "Cursor", "Codex", "Zed"):
        await row(name, "Not connected")
    assert "Windsurf" in await page.locator("#aiapps-missing").text_content()
    await (await row("Cursor", "Not connected")).get_by_role("button").click()
    await row("Cursor", "Connected")
    await row("Codex", "Not connected")
    await page.locator("#aiapps-all").click()
    for name in ("Claude Code", "Claude Desktop", "Cursor", "Codex", "Zed"):
        await row(name, "Connected")
    desktop = json.loads((pc / "Local/Claude-Data/claude_x/claude_desktop_config.json").read_text())
    assert "ventus" in desktop["mcpServers"]
    assert "other" in json.loads((pc / ".cursor/mcp.json").read_text())["mcpServers"]
    assert (pc / "Roaming/Zed/settings.json").read_text().startswith("// mine")
    codex = tomllib.loads((pc / ".codex/config.toml").read_text())
    assert codex["model"] == "x"
    claude = json.loads((pc / ".claude.json").read_text())["mcpServers"]["ventus"]
    for skills in (".claude", ".agents"):
        assert (pc / skills / "skills/ventus/SKILL.md").read_text(encoding="utf-8").startswith("---\nname: ventus\n")
    print("each app and Connect all work, and other settings stay")

    # What was written really starts a working server, and one Allow is enough for the whole session.
    for name, entry in (("Claude Code", claude), ("Codex", codex["mcp_servers"]["ventus"])):
        server = StdioServerParameters(command=entry["command"], args=entry["args"], env=entry["env"])
        async with stdio_client(server) as streams:
            async with ClientSession(*streams, client_info=Implementation(name=name, version="1")) as mcp:
                await mcp.initialize()
                call = asyncio.ensure_future(mcp.call_tool("new_tab", {"url": BASE + "/play"}))
                await page.wait_for_selector("#agent-allow", state="attached")
                await page.evaluate("closeSettings()")
                box = await page.locator("#agent-allow").bounding_box()
                assert box["y"] + box["height"] < await page.evaluate("innerHeight"), "Allow is out of sight"
                await page.locator("#agent-allow").click()
                assert not (await call).isError
                for tool, args in (("click_element", {"find": "Shadow deal"}), ("navigate", {"url": BASE + "/own"}),
                                   ("go_back", {}), ("type_text", {"find": "Name", "text": "Bo"})):
                    result = await mcp.call_tool(tool, args)
                    assert not result.isError, text(result)
                    assert not await page.locator("#agent-review").is_visible()
        await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
    print("the written settings connect, and nothing asks after the first Allow")

    await page.evaluate("openSettings('aiapps');outsideControl('new_key')")
    updating = await row("Claude Code", "Needs an update")
    await updating.get_by_role("button", name="Update").click()
    await row("Claude Code", "Connected")
    for name in ("Claude Code", "Claude Desktop", "Codex", "Cursor", "Zed"):
        entry = page.locator(".aiapps-row", has=page.get_by_text(name, exact=True))
        await entry.get_by_role("button", name="Disconnect").click()
        await row(name, "Not connected")
    assert not (pc / ".agents/skills/ventus").exists() and not (pc / ".claude/skills/ventus").exists()
    left = [f for f in pc.rglob("*") if f.is_file() and "ventus" in f.read_text(encoding="utf-8").lower()]
    assert not left, left
    print("a new key asks for an update, and disconnecting leaves nothing behind")


async def check_rules(page):
    """Two apps at once, and every setting on the AI Apps page."""
    ask = Approver(page)
    await page.evaluate("send('OpenInNewTab', {url:'%s/play'})" % BASE)
    await page.wait_for_function("state.active_url?.endsWith('/play')")
    await page.evaluate("openSettings('aiapps')")
    await page.locator("#toggle-allow-outside-control").click()
    await asyncio.sleep(1)
    review = page.locator("#agent-review")
    server = StdioServerParameters(command=str(CLI), args=["mcp"], env={"VENTUS_KEY": stored_key()})

    async def says(app, tool, words, **args):
        result = await app.call_tool(tool, args)
        assert result.isError and words in text(result), (tool, text(result))

    async def fine(app, tool, **args):
        result = await app.call_tool(tool, args)
        assert not result.isError, (tool, text(result))
        assert not await review.is_visible(), tool
        return text(result)

    async with stdio_client(server) as one, stdio_client(server) as two:
        async with ClientSession(*one, client_info=Implementation(name="Claude Code", version="1")) as first:
            await first.initialize()
            async with ClientSession(*two, client_info=Implementation(name="Codex", version="1")) as second:
                await second.initialize()
                await page.evaluate("closeSettings()")
                await ask.during(first.call_tool("get_current_url"), "Let Claude Code use Ventus?")
                await ask.during(second.call_tool("get_current_url"), "Let Codex use Ventus?")
                for _ in range(3):
                    for app in (first, second):
                        await fine(app, "click_element", find="Shadow deal")
                print("two apps take turns, each asked once")

                # Set the way a person does.
                await page.evaluate("openSettings('aiapps')")
                await page.locator("#aia-blocked-input").fill("https://LOCALHOST/account")
                await page.locator("#aia-blocked-input").press("Enter")
                for rule in ("pointer", "personal", "files"):
                    await page.locator(f"[data-outside-rule={rule}]").click()
                await page.get_by_text("Never", exact=True).click()
                assert "without asking" in await page.locator("#aia-ask-note").text_content()
                assert await page.locator("#aiapps-stop").is_visible()
                await page.evaluate("closeSettings()")
                await asyncio.sleep(.3)

                await says(first, "search_history", "turned this off", query="fixture")
                await says(first, "list_downloads", "turned this off")
                await says(first, "search_bookmarks", "turned this off", query="fixture")
                await says(first, "upload_file", "turned this off", path=__file__)
                await says(first, "navigate", "blocked this site", url="http://localhost:11434/private")
                await says(first, "new_tab", "blocked this site", url="http://localhost:11434/private")
                await fine(first, "navigate", url=BASE + "/play")
                await page.evaluate("send('OpenInNewTab', {url:'http://localhost:11434/private'})")
                await page.wait_for_function("state.active_url?.endsWith('/private')")
                tabs = json.loads(await fine(first, "list_tabs"))
                hidden = next(t for t in tabs if t["active"])
                assert hidden["url"] == "http://localhost:11434" and "Blocked" in hidden["title"], hidden
                other = next(t for t in tabs if "/play" in t["url"])
                await fine(first, "switch_tab", tab_id=other["tab_id"])
                await says(first, "switch_tab", "blocked this site", tab_id=hidden["tab_id"])
                await fine(first, "get_current_url")

                # The user opens another workspace: the app may look for its tab, not use theirs.
                await page.evaluate("send('NewWorkspace', {name:'Mine'})")
                await page.wait_for_function("!state.active_url?.includes('/play')")
                for tool, args in (("navigate", {"url": BASE + "/own"}), ("get_page_text", {}), ("type_keys", {"text": "x"})):
                    await says(first, tool, "looking at another tab", **args)
                spaces = json.loads(await fine(first, "list_workspaces"))
                await says(first, "navigate", "looking at another tab", url=BASE + "/own")
                await fine(first, "switch_workspace", workspace_id=next(w for w in spaces if not w["active"])["workspace_id"])
                await fine(first, "switch_tab", tab_id=other["tab_id"])
                await fine(first, "navigate", url=BASE + "/play")

                # An app that gives up on a call takes back its question and keeps its permission.
                call = asyncio.ensure_future(first.call_tool("ask_user", {"reason": "Say hi"}))
                await review.wait_for(state="visible")
                await first.send_notification(ClientNotification(CancelledNotification(
                    method="notifications/cancelled",
                    params=CancelledNotificationParams(requestId=first._request_id - 1))))
                await review.wait_for(state="hidden")
                call.cancel()
                await fine(first, "get_current_url")

                # A pause is for every app, also when one of them leaves.
                await page.evaluate("pauseAgent()")
                waiting = asyncio.ensure_future(first.call_tool("list_tabs", {}))
                await asyncio.sleep(.5)
                assert not waiting.done()
                await page.evaluate("pauseAgent()")
                assert not (await waiting).isError
                await fine(second, "list_tabs")
                print("blocked sites, workspaces, cancelled calls and pausing work")
                await page.evaluate("pauseAgent()")
            await asyncio.sleep(1.5)
            assert await page.evaluate("agentPaused")
            waiting = asyncio.ensure_future(first.call_tool("list_tabs", {}))
            await asyncio.sleep(.5)
            assert not waiting.done(), "the other app leaving ended the pause"
            await page.evaluate("pauseAgent()")
            assert not (await waiting).isError
    await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)

    # A new app on the blocked page: no question, and nothing about the page.
    await page.evaluate("id => send('SwitchTab', {id})", hidden["tab_id"])
    await page.wait_for_function("state.active_url?.endsWith('/private')")
    async with stdio_client(server) as streams:
        async with ClientSession(*streams, client_info=Implementation(name="Zed", version="1")) as mcp:
            await mcp.initialize()
            assert "/private" not in await fine(mcp, "get_current_url")
            assert "Zed controls Ventus" in await page.locator("#agent-task").text_content()
            for tool in ("get_page_text", "screenshot", "read_console", "get_page_interactive_elements"):
                await says(mcp, tool, "blocked this site")
            await says(mcp, "navigate", "blocked this site", url=BASE + "/play")
            await fine(mcp, "new_tab", url=BASE + "/play")
            await ask.during(mcp.call_tool("ask_user", {"reason": "Say hi"}), "needs your help")
            # Leaving "Never" asks the apps that nobody allowed yet.
            await page.evaluate("setOutsideRule('ask','once')")
            await asyncio.sleep(.3)
            await ask.during(mcp.call_tool("get_current_url"), "Let Zed use Ventus?")
            await page.evaluate("setOutsideRule('ask','never')")
            # Stop holds, even when the setting is never to ask.
            await page.evaluate("send('AiStop')")
            await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
            await ask.during(mcp.call_tool("get_current_url"), "Let Zed use Ventus?")
            await fine(mcp, "get_current_url")
            await page.evaluate("send('AiStop')")
            await page.wait_for_selector("#agent-controls", state="hidden", timeout=5000)
    saved = await page.evaluate("state.settings.ai.outside")
    assert saved["blocked_sites"] == ["localhost"] and saved["ask"] == "never" and not saved["files"], saved
    print("never asking, blocked sites, private lists and uploads follow the settings")


PROFILE = []


async def main(directory, check):
    PROFILE[:] = [Path(directory)]
    settings = {"ai": {"default_provider": "ollama", "default_model": "fixture"},
                "privacy": {"https_only": False, "auto_crash_report": False, "ad_blocker_enabled": False}}
    with sqlite3.connect(Path(directory) / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.executemany("INSERT INTO settings VALUES (?,?)",
                       [("app_settings", json.dumps(settings)), ("onboarding_done", "true")])
    db.close()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, VENTUS_DATA_DIR=directory, RUST_LOG="ventus=info",
               WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}")
    proc = subprocess.Popen([EXE], env=env)
    try:
        async with async_playwright() as playwright:
            for _ in range(80):
                await asyncio.sleep(.25)
                assert proc.poll() is None, proc.returncode
                try:
                    browser = await playwright.chromium.connect_over_cdp(f"http://127.0.0.1:{port}", timeout=1500)
                    break
                except Exception:
                    pass
            page = browser.contexts[0].pages[0]
            await page.wait_for_function("window.__neura && state.settings?.ai?.default_provider === 'ollama'")
            await check(page)
        log = (Path(directory) / "ventus.log").read_text(encoding="utf-8", errors="replace")
        for secret in (stored_key(), "Ada", "Grace", "Library card", "/private"):
            assert secret not in "\n".join(l for l in log.splitlines() if "ventus::control" in l or "ventus::ai" in l)
        assert stored_key() not in log and "outside call" in log
        print("logs hold no key and no page content")
    finally:
        close = f"(Get-Process -Id {proc.pid} -ErrorAction SilentlyContinue).CloseMainWindow()"
        subprocess.run(["powershell.exe", "-NoProfile", "-Command", close], capture_output=True)
        try:
            print("Ventus closed with code", proc.wait(timeout=15))
        except subprocess.TimeoutExpired:
            proc.terminate()
            raise AssertionError("Ventus did not close")
        try:
            win32cred.CredDelete(CREDENTIAL, win32cred.CRED_TYPE_GENERIC)
        except pywintypes.error:
            pass


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", 11434), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    # All parts by default, or one: `test-mcp.py access`, `tools`, `connect` or `rules`.
    for name, part in {"access": check, "tools": check_tools, "connect": check_connect,
                       "rules": check_rules}.items():
        if sys.argv[1:] not in ([], [name]):
            continue
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile:
            try:
                asyncio.run(asyncio.wait_for(main(profile, part), 150))
            except BaseException:
                log = Path(profile) / "ventus.log"
                if log.exists():
                    lines = log.read_text(encoding="utf-8", errors="replace").splitlines()
                    print("\n".join(l for l in lines if "control" in l or "ERROR" in l or "ventus::ai" in l)[-3000:])
                raise
            time.sleep(1)
