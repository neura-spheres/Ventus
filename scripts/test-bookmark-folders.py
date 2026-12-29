"""Run against a debug Ventus build with a disposable profile. Requires Playwright.

Imports nested folders, then works on them the way a person does: opens the menus on the bar, drags,
renames, sorts, deletes and undoes.
"""

import json
import os
import socket
import sqlite3
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path
from playwright.sync_api import sync_playwright

EXE = Path(__file__).resolve().parents[1] / "target/debug/ventus.exe"
FILE = """<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><p>
<DT><H3 PERSONAL_TOOLBAR_FOLDER="true">Bar</H3><DL><p>
  <DT><H3>Coll</H3><DL><p>
    <DT><H3>Tools</H3><DL><p>
      <DT><H3>Broker</H3><DL><p><DT><A HREF="https://vps.test/">VPS</A></DL><p>
      <DT><A HREF="https://chart.test/">Chart</A>
    </DL><p>
    <DT><A HREF="https://two.test/">Page 10</A>
    <DT><A HREF="https://one.test/">Page 2</A>
  </DL><p>
  <DT><H3>News</H3><DL><p><DT><A HREF="https://news.test/">Paper</A></DL><p>
  <DT><A HREF="https://loose.test/">Loose</A>
</DL><p></DL><p>"""

# Everything as one tree of names, like {"Coll": {"Tools": {...}, "Page 2": None}}.
TREE = """() => {
  const at = id => Object.fromEntries(bmChildren(id).map(e => e.folder
    ? [bmFolder(e.id).name, at(e.id)] : [bmPage(e.id).title, null]));
  return JSON.stringify(at(null));
}"""


@contextmanager
def ventus(root, pw):
    settings = {"appearance": {"show_bookmarks_bar": True}}
    with sqlite3.connect(root / "neura.db") as db:
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        db.executemany(
            "INSERT INTO settings VALUES (?,?)",
            [("app_settings", json.dumps(settings)), ("onboarding_done", "true")],
        )
    db.close()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(
        os.environ,
        VENTUS_DATA_DIR=str(root),
        # Without the second one, a window that others cover stops drawing and nothing can be clicked.
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port} --disable-backgrounding-occluded-windows",
    )
    proc = subprocess.Popen([EXE, "--new-window"], env=env)
    try:
        for _ in range(300):
            time.sleep(0.25)
            assert proc.poll() is None
            try:
                url = f"http://127.0.0.1:{port}"
                browser = pw.chromium.connect_over_cdp(url, timeout=1800)
                break
            except Exception:
                pass
        else:
            raise RuntimeError("Debug window unavailable")
        page = browser.contexts[0].pages[0]
        page.errors = []
        page.on("pageerror", lambda error: page.errors.append(str(error)[:300]))
        page.set_default_timeout(8000)
        page.wait_for_function("window.__neura && state.settings && state.bookmarks")
        yield page
        assert not page.errors, page.errors
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def tree(page):
    return json.loads(page.evaluate(TREE))


def expect(page, wanted):
    """Waits for this tree, in this order."""
    text = json.dumps(wanted, separators=(",", ":"))
    try:
        page.wait_for_function(f"text => ({TREE})() === text", arg=text)
    except Exception:
        raise AssertionError(f"\nwanted {text}\nfound  {json.dumps(tree(page))}")


def chip(page, name):
    return page.locator(f'#bookmarks-bar [data-label="{name}"]')


def open_folder(page, name):
    # A folder that something was held over may be open already, and a click would close it.
    page.evaluate("closeFolderModal()")
    chip(page, name).click()


def row(page, name):
    """A row of the open popups."""
    return page.locator(f'.folder-panel .fm-item[data-label="{name}"]')


def tree_row(page, name):
    return page.locator(f'#bookmarks-list .bm-row[data-label="{name}"]')


def point(target, y=0.5, x=0.5):
    box = target.bounding_box()
    return box["x"] + box["width"] * x, box["y"] + box["height"] * y


def drag(page, source, *stops):
    """Each stop is (target, y), (target, y, seconds to hold there) or (target, y, seconds, x).
    Targets are looked up on arrival, because folders open on the way."""
    page.mouse.move(*point(source))
    page.mouse.down()
    x, y = point(source)
    page.mouse.move(x + 8, y + 3, steps=3)
    for target, at, *hold in stops:
        target.wait_for()
        x, y = point(target, at, *hold[1:])
        page.mouse.move(x, y, steps=8)
        page.mouse.move(x + 1, y, steps=2)
        page.wait_for_timeout(1000 * (hold[0] if hold else 0.15))
        # Windows repeats the drag for as long as it is held. What moved aside needs that here too.
        page.mouse.move(x, y)
        page.mouse.move(x + 1, y)
    page.mouse.up()
    page.wait_for_function("!dragKind")


def menu(page, target, label):
    target.click(button="right")
    page.locator("#ctx-menu .ctx-item", has_text=label).first.click()


def undo(page):
    page.locator("#toast-container button", has_text="Undo").click()


def exercise(page, root):
    file = root / "favorites.html"
    file.write_text(FILE, encoding="utf8")
    page.evaluate(
        "path => send('BookmarkImport', {path, name: 'a file'})", str(file)
    )
    broker = {"VPS": None}
    tools = {"Broker": broker, "Chart": None}
    coll = {"Tools": tools, "Page 10": None, "Page 2": None}
    start = {"Coll": coll, "News": {"Paper": None}, "Loose": None}
    expect(page, start)
    print("Nested import passed", flush=True)

    # Menus open one after another by pointing, and Escape closes the last one.
    chip(page, "Coll").click()
    row(page, "Tools").hover()
    row(page, "Broker").hover()
    row(page, "VPS").wait_for()
    assert page.locator(".folder-panel").count() == 3
    rects = page.evaluate(
        "() => [...document.querySelectorAll('.folder-panel')].map(p => p.getBoundingClientRect().toJSON())"
    )
    assert all(r["left"] >= 0 and r["right"] <= page.evaluate("innerWidth") for r in rects)
    assert rects[1]["left"] >= rects[0]["right"] or rects[1]["right"] <= rects[0]["left"]
    page.keyboard.press("Escape")
    assert page.locator(".folder-panel").count() == 2
    page.keyboard.press("ArrowDown")
    page.keyboard.press("ArrowRight")
    page.wait_for_function("document.querySelectorAll('.folder-panel').length === 3")
    page.keyboard.press("ArrowLeft")
    assert page.locator(".folder-panel").count() == 2
    chip(page, "Coll").click()
    assert page.locator(".folder-panel").count() == 0
    print("Folder menus passed", flush=True)

    # Out of a folder to the end of another, through folders that open on the way.
    open_folder(page, "Coll")
    drag(page, row(page, "Page 2"), (row(page, "Tools"), 0.5, 0.9), (row(page, "Broker"), 0.5, 0.9), (row(page, "VPS"), 0.9))
    expect(page, {**start, "Coll": {"Tools": {"Broker": {"VPS": None, "Page 2": None}, "Chart": None}, "Page 10": None}})
    undo(page)
    expect(page, start)
    # The order in a menu, a folder into a folder, and never into itself.
    open_folder(page, "Coll")
    drag(page, row(page, "Page 2"), (row(page, "Page 10"), 0.1))
    expect(page, {**start, "Coll": {"Tools": tools, "Page 2": None, "Page 10": None}})
    page.evaluate("closeFolderModal()")
    drag(page, chip(page, "News"), (chip(page, "Coll"), 0.5, 0.3))
    expect(page, {"Coll": {"Tools": tools, "Page 2": None, "Page 10": None, "News": {"Paper": None}}, "Loose": None})
    undo(page)
    coll = {"Tools": tools, "Page 2": None, "Page 10": None}
    start = {**start, "Coll": coll}
    expect(page, start)
    open_folder(page, "Coll")
    row(page, "Tools").hover()
    row(page, "Broker").wait_for()
    drag(page, row(page, "Tools"), (row(page, "Broker"), 0.5, 0.3))
    page.wait_for_timeout(300)
    expect(page, start)
    page.evaluate("closeFolderModal()")
    print("Dragging in menus passed", flush=True)

    # Right-click: rename, new folder inside, sort, delete with what is inside, and undo.
    menu(page, chip(page, "News"), "Rename")
    page.locator("#bm-edit-name").fill("Papers")
    page.keyboard.press("Enter")
    expect(page, {"Coll": coll, "Papers": {"Paper": None}, "Loose": None})
    menu(page, chip(page, "Papers"), "New folder inside")
    page.locator("#bm-edit-name").fill("Old")
    page.locator("#bm-edit-save").click()
    expect(page, {"Coll": coll, "Papers": {"Paper": None, "Old": {}}, "Loose": None})
    menu(page, chip(page, "Papers"), "Sort by name")
    papers = {"Old": {}, "Paper": None}
    expect(page, {"Coll": coll, "Papers": papers, "Loose": None})
    menu(page, chip(page, "Coll"), "Delete")
    expect(page, {"Papers": papers, "Loose": None})
    undo(page)
    start = {"Coll": coll, "Papers": papers, "Loose": None}
    expect(page, start)
    menu(page, chip(page, "Loose"), "Edit")
    page.locator("#bm-edit-name").fill("Kept")
    page.locator("#bm-edit-folder").evaluate(
        "select => { select.value = [...select.options].find(o => o.text.trim() === 'Broker').value; select.dispatchEvent(new Event('change')) }"
    )
    page.locator("#bm-edit-save").click()
    expect(page, {"Coll": {**coll, "Tools": {"Broker": {**broker, "Kept": None}, "Chart": None}}, "Papers": papers})
    undo(page)
    expect(page, start)
    menu(page, chip(page, "Loose"), "Edit")
    page.locator("#bm-edit-name").fill("Kept")
    page.locator("#bm-edit-save").click()
    start = {"Coll": coll, "Papers": papers, "Kept": None}
    expect(page, start)
    print("Menus and dialog passed", flush=True)

    # The order on the bar. Dropping redraws it, and the drag must still end.
    drag(page, chip(page, "Kept"), (chip(page, "Coll"), 0.5, 0.2, 0.02))
    expect(page, {"Kept": None, "Coll": coll, "Papers": papers})
    drag(page, chip(page, "Papers"), (chip(page, "Kept"), 0.5, 0.2, 0.02))
    expect(page, {"Papers": papers, "Kept": None, "Coll": coll})
    open_folder(page, "Coll")
    row(page, "Tools").hover()
    row(page, "Broker").wait_for()
    chip(page, "Papers").hover()
    row(page, "Paper").wait_for()
    page.evaluate("closeFolderModal()")
    page.evaluate("send('BookmarkMoveItems', {items: ['Coll', 'Papers', 'Kept'].map(name => computeBarEntries().find(e => (bmFolder(e.id) || bmPage(e.id) || {}).name === name || (bmPage(e.id) || {}).title === name))})")
    expect(page, start)
    print("Order on the bar passed", flush=True)

    # Let go on another bookmark too early for a folder: nothing happens, and no tab opens.
    page.evaluate("send('BookmarkAddUrl', {url: 'https://extra.test/', title: 'Extra'})")
    expect(page, {**start, "Extra": None})
    tabs = page.evaluate("state.tabs.length")
    drag(page, chip(page, "Extra"), (chip(page, "Kept"), 0.5))
    page.wait_for_timeout(500)
    assert page.evaluate("state.tabs.length") == tabs
    assert not page.evaluate("!!_bmDialog")
    expect(page, {**start, "Extra": None})
    page.evaluate("send('BookmarkRemove', {url: 'https://extra.test/'})")
    expect(page, start)

    # What does not fit on the bar opens while something is held over its button.
    page.evaluate("document.getElementById('bookmarks-bar').style.maxWidth = '150px'; renderBookmarksBar(true)")
    more = page.locator(".bm-bar-overflow-btn")
    more.wait_for()
    drag(page, chip(page, "Coll"), (more, 0.5, 0.9), (row(page, "Papers"), 0.5, 0.3))
    expect(page, {"Papers": {**papers, "Coll": coll}, "Kept": None})
    undo(page)
    expect(page, start)
    page.evaluate("closeFolderModal(); document.getElementById('bookmarks-bar').style.maxWidth = ''; renderBookmarksBar(true)")
    page.wait_for_function("!document.querySelector('.bm-bar-overflow-btn')")
    print("Overflow passed", flush=True)

    # Folder and address at once, with one undo for both.
    menu(page, chip(page, "Kept"), "Edit")
    page.locator("#bm-edit-url").fill("moved.test")
    page.locator("#bm-edit-folder").evaluate(
        "select => { select.value = [...select.options].find(o => o.text.trim() === 'Papers').value; select.dispatchEvent(new Event('change')) }"
    )
    page.locator("#bm-edit-save").click()
    expect(page, {"Coll": coll, "Papers": {**papers, "Kept": None}})
    assert page.evaluate("state.bookmarks.find(b => b.title === 'Kept').url") == "https://moved.test/"
    undo(page)
    expect(page, start)
    assert page.evaluate("state.bookmarks.find(b => b.title === 'Kept').url") == "https://loose.test/"
    # A mistake in the window saves nothing, and Tab stays inside it.
    menu(page, chip(page, "Coll"), "Rename")
    page.locator("#bm-edit-name").fill("Wrong")
    page.locator("#bm-edit-folder").evaluate(
        "select => { select.value = BM_NEW_FOLDER; select.dispatchEvent(new Event('change')) }"
    )
    page.locator("#bm-edit-new").fill("")
    page.locator("#bm-edit-save").click()
    page.locator("#bm-edit-error").wait_for()
    for _ in range(7):
        page.keyboard.press("Tab")
        assert page.evaluate("!!document.activeElement.closest('#bm-edit-modal')")
    page.keyboard.press("Escape")
    expect(page, start)
    print("Edit window passed", flush=True)

    # The bar and its menus with the keyboard only.
    page.evaluate("document.querySelector('#bookmarks-bar .bm-bar-item').focus()")
    page.keyboard.press("ArrowRight")
    page.keyboard.press("ArrowDown")
    page.wait_for_function("document.activeElement.dataset.label === 'Old'")
    page.keyboard.press("Escape")
    assert page.evaluate("document.activeElement.dataset.label") == "Papers"

    # Settings closes the menus and has the keys to itself.
    open_folder(page, "Coll")
    menu(page, row(page, "Tools"), "Manage bookmarks")
    page.locator("#section-bookmarks").wait_for()
    assert page.locator(".folder-panel").count() == 0
    page.wait_for_function("document.activeElement.dataset.label === 'Tools'")
    page.keyboard.press("ArrowDown")
    assert page.evaluate("!!document.activeElement.closest('#bookmarks-list')")
    # Things from different folders into the folder that one of them is in.
    page.evaluate("clearBmPicks(); _bmOpen.clear(); toggleAllBmFolders()")
    tree_row(page, "Page 2").click(modifiers=["Control"])
    tree_row(page, "Paper").click(modifiers=["Control"])
    page.locator("#bookmarks-picked button", has_text="Move").click()
    page.locator("#bm-edit-save").click()
    expect(page, {"Coll": {"Tools": tools, "Page 10": None, "Page 2": None, "Paper": None}, "Papers": {"Old": {}}, "Kept": None})
    undo(page)
    expect(page, start)
    tree_row(page, "Page 2").click(modifiers=["Control"])
    page.evaluate("closeSettings(); _bmOpen.clear(); _bmOpen.add(computeBarEntries()[1].id)")
    assert page.evaluate("_bmPicked.size") == 0
    print("Settings and selection passed", flush=True)

    # The tree in the settings.
    page.keyboard.press("Control+Shift+O")
    page.locator("#section-bookmarks").wait_for()
    # Papers is open: a folder was made in it.
    assert page.locator("#bookmarks-list .bm-row").count() == 5
    page.locator("#bookmark-expand").click()
    assert page.locator("#bookmarks-list .bm-row").count() == 3
    page.locator("#bookmark-expand").click()
    assert page.locator("#bookmarks-list .bm-row").count() == 11
    page.locator("#bookmark-search").fill("vps")
    assert "Coll / Tools / Broker" in tree_row(page, "VPS").inner_text()
    page.locator("#bookmark-search-clear").click()
    drag(page, tree_row(page, "Broker"), (tree_row(page, "Papers"), 0.5, 0.3))
    moved = {"Coll": {**coll, "Tools": {"Chart": None}}, "Papers": {**papers, "Broker": broker}, "Kept": None}
    expect(page, moved)
    tree_row(page, "VPS").wait_for()  # A folder that moved has another id and is still open.
    undo(page)
    expect(page, start)
    tree_row(page, "Page 2").click(modifiers=["Control"])
    tree_row(page, "Kept").click(modifiers=["Control"])
    assert page.locator("#bookmarks-picked-count").inner_text() == "2 selected"
    drag(page, tree_row(page, "Kept"), (tree_row(page, "Old"), 0.5, 0.3))
    expect(page, {"Coll": {"Tools": tools, "Page 10": None}, "Papers": {"Old": {"Page 2": None, "Kept": None}, "Paper": None}})
    assert page.locator("#bookmarks-picked").is_hidden()
    undo(page)
    expect(page, start)
    tree_row(page, "Papers").focus()
    page.keyboard.press("Alt+ArrowUp")
    expect(page, {"Papers": papers, "Coll": coll, "Kept": None})
    page.keyboard.press("Delete")
    expect(page, {"Coll": coll, "Kept": None})
    page.keyboard.press("Control+z")
    expect(page, {"Papers": papers, "Coll": coll, "Kept": None})
    assert page.locator("#bookmarks-list").evaluate("el => el.scrollWidth <= el.clientWidth")
    print("Tree in the settings passed", flush=True)


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile,
        sync_playwright() as pw,
        ventus(Path(profile), pw) as page,
    ):
        exercise(page, Path(profile))
