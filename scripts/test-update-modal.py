"""Run with Python Playwright and Edge. Exercises the actual release-note renderer and CSS."""
from pathlib import Path
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
source = (ROOT / "src/ui/chrome.html").read_text(encoding="utf8")
token = "abcdefghijklmnopqrstuvwxyz0123456789" * 8
notes = """This prerelease is mostly about the AI sidebar. You can now sign in with your ChatGPT plan, pick from newer models, and let the AI actually use the browser for you, with approvals so it does not click around without asking. It also folds in a big performance pass, smoother popups, a fresh uBlock Origin build, and a few fixes for crash recovery and permissions while we keep testing v1.0.47.

## What's changed

### AI sidebar and browser agent

- Long link https://example.test/""" + token + "\n- Inline code " + chr(96) + token + chr(96) + "\n> " + token + "\n## " + token


def block(start, end):
    return source[source.index(start):source.index(end, source.index(start))]


with sync_playwright() as playwright:
    browser = playwright.chromium.launch(channel="msedge", headless=True)
    page = browser.new_page()
    head = source[:source.index("</head>")]
    font = next((ROOT / "target/debug/build").glob("ventus-*/out/google_sans_data_url.txt"), None)
    if font:
        head = head.replace("__GOOGLE_SANS_WOFF2__", font.read_text())
    page.set_content(head + "</head><body>" + block('<div id="update-modal">', '<!-- UPDATE TOAST -->') + "</body>")
    page.add_script_tag(content="let __updateModalVersion; function setChromeOverlayForEl() {}\n" +
                        block("function updateModalCopy(", "function minimizeUpdateModal(") +
                        block("function showUpdateModal(", "function showUpdateToast(") +
                        block("function escHtml(", "function escAttr(") +
                        block("function renderReleaseNotes(", "function openReleaseLink("))
    for width, height in [(960, 720), (392, 500), (320, 360)]:
        page.set_viewport_size({"width": width, "height": height})
        page.evaluate("notes => showUpdateModal({status:'available',version:'1.0.47-pre26121201',notes})", notes)
        page.evaluate("document.fonts.ready")
        page.wait_for_timeout(300)
        metrics = page.evaluate("""() => {
            const panel = document.querySelector('.update-modal-panel');
            const body = document.querySelector('.rn-body');
            const actions = document.querySelector('.update-modal-actions');
            body.scrollTop = body.scrollHeight;
            return {x:body.scrollWidth-body.clientWidth, y:body.scrollTop,
              buttonsFit:[...actions.children].every(b=>getComputedStyle(b).whiteSpace==='nowrap' && b.scrollWidth<=b.clientWidth),
              reachable:actions.getBoundingClientRect().bottom <= panel.getBoundingClientRect().bottom,
              clipped:panel.scrollWidth > panel.clientWidth || panel.scrollHeight > panel.clientHeight,
              lastVisible:body.lastElementChild.getBoundingClientRect().bottom <= body.getBoundingClientRect().bottom+1};
        }""")
        print(width, height, metrics)
        assert metrics["x"] == 0 and metrics["y"] > 0 and metrics["lastVisible"]
        assert metrics["buttonsFit"] and metrics["reachable"] and not metrics["clipped"]
    browser.close()
