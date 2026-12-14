"""Run against a debug Ventus build with a disposable profile. Requires Playwright, cryptography, rustc and a JDK."""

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

EXE = Path(__file__).resolve().parents[1] / "target/debug/ventus.exe"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.seen.append(self.path)
        self.send_response(200)
        if self.path.endswith(".jnlp"):
            self.send_header(
                "Content-Disposition", 'attachment; filename="hello test.jnlp"'
            )
            self.send_header("Content-Type", "application/x-java-jnlp-file")
            data = b"<jnlp/>"
        elif self.path.endswith(".jar"):
            self.send_header(
                "Content-Disposition", 'attachment; filename="hello test.jar"'
            )
            self.send_header("Content-Type", "application/java-archive")
            data = self.server.jar
        else:
            self.send_header("Content-Type", "text/html")
            data = b'<title>HTTP fixture</title><a href="/hello.jar" id="download">Download</a><a href="/hello.jnlp" id="jnlp">JNLP</a>'
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def wait_for(predicate, page, timeout=15):
    deadline = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() >= deadline:
            raise AssertionError(
                "Timed out waiting for " + str(page.evaluate("state.active_url"))
            )
        page.wait_for_timeout(100)


def check_background_revocation(page, env, site, rule, secure):
    # Use the same temporary WebView2 profile and SQLite file in two OS processes.
    page.evaluate("value=>send('EditTrust',{kind:'certificates',value})",rule)
    page.wait_for_function("state.trust.certificates.length===1")
    page.evaluate("send('Navigate',{url:'neura://newtab'})")
    wait_for(lambda:len(page.context.pages)==1,page)
    proc=subprocess.Popen([EXE,"--new-window"],env=env)
    try:
        wait_for(lambda:len(page.context.pages)>1,page,90)
        second=next(p for p in page.context.pages if p!=page)
        second.wait_for_function("window.__neura && state.trust?.certificates?.length===1",timeout=45000)
        second.evaluate("value=>send('EditTrust',{kind:'certificates',value,remove:true})",rule)
        second.wait_for_function("state.trust.certificates.length===0")
        second.wait_for_timeout(700)
        assert page.evaluate("state.trust.certificates.length===1"),"fixture lost stale window"
        page.evaluate("url=>send('Navigate',{url})",site+"/background")
        page.wait_for_timeout(3200)
        print("Background TLS",secure.seen,page.evaluate("state.trust.certificates.length"),flush=True)
        assert "/background" not in secure.seen
        page.wait_for_function("state.trust.certificates.length===0")
        second.evaluate("url=>send('Navigate',{url})",site+"/foreground")
        second.wait_for_timeout(2500)
        assert "/foreground" not in secure.seen
        print("Two-process TLS revocation passed",flush=True)
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def exercise(page, root, server, env):
    page.set_default_timeout(18000)
    page.wait_for_function(
        "window.__neura && state.trust && state.settings.privacy.https_only"
    )
    origin = f"http://127.0.0.2:{server.server_port}"

    def navigate(path):
        page.evaluate("url=>send('Navigate',{url})", origin + path)

    def received(path):
        wait_for(lambda: path in server.seen, page)

    def trust():
        page.evaluate("openSettings('trust')")
        page.locator("#section-trust").wait_for()
        assert page.locator("#section-trust").evaluate(
            "el=>el.scrollWidth<=el.clientWidth"
        )
        page.locator("#trust-http summary").click()
        page.locator("#trust-http input").fill("https://bad.test")
        page.locator("#trust-http button[type=submit]").click()
        page.get_by_text("Use http:// for this exception.", exact=True).wait_for()
        assert page.locator("#dev-confirm-overlay").count() == 0
        page.locator("#trust-http input").fill(origin)
        page.locator("#trust-http button[type=submit]").click()
        page.locator("#dev-confirm-cancel").click()
        assert page.evaluate("state.trust.http.length") == 0
        page.locator("#trust-http button[type=submit]").click()
        page.locator("#dev-confirm-ok").click()
        page.wait_for_function(
            "state.trust.http.length===1 && !document.querySelector('#trust-http input').value"
        )
        page.locator("#trust-edge summary").click()
        page.locator("#trust-edge input").fill(origin)
        page.locator("#trust-edge button[type=submit]").click()
        page.wait_for_function(
            "state.trust.edge.length===1 && !document.querySelector('#trust-edge input').value"
        )
        page.evaluate("closeSettings()")

    from cryptography import x509
    from cryptography.hazmat.primitives import serialization, hashes
    from cryptography.hazmat.primitives.asymmetric import rsa
    import ipaddress
    import ssl
    import datetime

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "127.0.0.2")])
    now = datetime.datetime.now(datetime.timezone.utc)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=10))
        .not_valid_after(now + datetime.timedelta(days=1))
        .add_extension(
            x509.SubjectAlternativeName(
                [x509.IPAddress(ipaddress.ip_address("127.0.0.2"))]
            ),
            critical=False,
        )
        .sign(key, hashes.SHA256())
    )
    (root / "cert.pem").write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    (root / "key.pem").write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(root / "cert.pem", root / "key.pem")
    with ThreadingHTTPServer(("127.0.0.2", 0), Handler) as secure:
        secure.socket = tls.wrap_socket(secure.socket, server_side=True)
        secure.seen = []
        threading.Thread(target=secure.serve_forever, daemon=True).start()
        site = f"https://127.0.0.2:{secure.server_port}"
        rule = site + " " + cert.fingerprint(hashes.SHA256()).hex()
        page.evaluate("value=>send('EditTrust',{kind:'certificates',value})", rule)
        page.wait_for_function("state.trust.certificates.length===1")
        page.evaluate("url=>send('Navigate',{url})", site + "/pinned")
        wait_for(lambda: "/pinned" in secure.seen, page)
        print("TLS results", secure.seen, page.evaluate("state.active_url"), flush=True)
        assert "/pinned" in secure.seen
        # Remove the last content WebView before revoking trust. Only chrome remains.
        page.evaluate("send('Navigate',{url:'neura://newtab'})")
        page.wait_for_function("state.active_url==='neura://newtab'")
        wait_for(lambda: len(page.context.pages) == 1, page)
        page.evaluate(
            "value=>send('EditTrust',{kind:'certificates',value,remove:true})", rule
        )
        page.wait_for_function("state.trust.certificates.length===0")
        page.wait_for_timeout(1000)
        page.evaluate("url=>send('Navigate',{url})", site + "/removed")
        page.wait_for_timeout(4000)
        print("TLS removal", secure.seen, page.evaluate("state.active_url"), flush=True)
        assert "/removed" not in secure.seen
        check_background_revocation(page,env,site,rule,secure)
        # An HTTP request in the app panel upgrades in the panel only.
        page.evaluate("value=>send('EditTrust',{kind:'certificates',value})", rule)
        page.wait_for_function("state.trust.certificates.length===1")
        page.evaluate("send('Navigate',{url:'neura://newtab'})")
        page.wait_for_function("state.active_url==='neura://newtab'")
        page.evaluate(
            "url=>send('AppPanelSelect',{url})",
            site.replace("https:", "http:") + "/panel",
        )
        wait_for(lambda: "/panel" in secure.seen, page)
        assert page.evaluate("state.active_url") == "neura://newtab"
        page.evaluate("send('AppPanelClose')")
        page.evaluate(
            "value=>send('EditTrust',{kind:'certificates',value,remove:true})", rule
        )
        page.wait_for_function("state.trust.certificates.length===0")
        print("App panel upgrade passed", flush=True)
        secure.shutdown()
    navigate("/first")
    page.get_by_text("Continue to HTTP", exact=True).click(timeout=30000)
    received("/first")
    print("HTTP once passed", flush=True)
    navigate("/second")
    page.get_by_text("Continue to HTTP", exact=True).wait_for(timeout=30000)
    assert "/second" not in server.seen
    trust()
    navigate("/saved")
    received("/saved")
    edge = page.locator("#btn-legacy")
    edge.wait_for()
    assert edge.evaluate(
        "el=>el.clientWidth>22 && el.scrollWidth<=el.clientWidth && getComputedStyle(el).whiteSpace==='nowrap'"
    )
    assert page.evaluate("""()=> {
        const saved=state.active_url;
        try {
            state.active_url='https://user@example.test/';
            return trustSite()==='';
        } finally {state.active_url=saved}
    }""")
    with sqlite3.connect(root / "neura.db") as db:
        saved = db.execute(
            "select value from settings where key='local_site_trust_v1'"
        ).fetchone()
        assert json.loads(saved[0])["http"] == [origin]
    print("HTTP saved exception passed", flush=True)
    java = shutil.which("java")
    assert java
    page.evaluate("value=>send('EditTrust',{kind:'java',value})", java)
    page.wait_for_function("state.trust.java.length>0")
    source = next(p for p in page.context.pages if p.url.startswith(origin))
    source.locator("#download").click(no_wait_after=True)
    page.wait_for_function("state.downloads?.some(d=>d.status==='review')")
    page.evaluate(
        "send('KeepDownload',{id:state.downloads.find(d=>d.status==='review').id})"
    )
    page.wait_for_function("state.downloads?.some(d=>d.status==='complete')")
    assert not (root / "ran.txt").exists()
    page.evaluate(
        "send('OpenFile',{path:state.downloads.find(d=>d.status==='complete').local_path})"
    )
    wait_for(lambda: (root / "ran.txt").exists(), page)
    assert (root / "ran.txt").read_text() == "OK"
    print("JAR review, keep, open with selected runtime passed", flush=True)
    page.evaluate(
        "value=>send('EditTrust',{kind:'javaws',value})", str(root / "javaws.exe")
    )
    page.wait_for_function("state.trust.javaws.length>0")
    navigate("/jnlp-test")
    received("/jnlp-test")
    source = next(p for p in page.context.pages if p.url.startswith(origin))
    source.locator("#jnlp").click(no_wait_after=True)
    page.wait_for_function("state.downloads?.some(d=>d.status==='review')")
    page.evaluate(
        "send('KeepDownload',{id:state.downloads.find(d=>d.status==='review').id})"
    )
    page.wait_for_function(
        "state.downloads.filter(d=>d.status==='complete').length===2"
    )
    page.evaluate(
        "send('OpenFile',{path:state.downloads.find(d=>d.local_path.endsWith('.jnlp')).local_path})"
    )
    wait_for(lambda: (root / "received.txt").exists(), page)
    assert (
        Path((root / "received.txt").read_text(encoding="utf8"))
        == root / "hello test.jnlp"
    )
    print("JNLP handler received the correct file", flush=True)
    page.evaluate("openSettings('trust')")
    page.locator("#trust-edge .trust-list button").click()
    page.locator("#btn-legacy").wait_for(state="hidden")
    page.locator("#trust-http .trust-list button").click()
    page.wait_for_function("state.trust.http.length===0")
    page.evaluate("closeSettings()")
    navigate("/removed")
    page.get_by_text("Continue to HTTP", exact=True).wait_for(timeout=30000)
    assert "/removed" not in server.seen
    print("HTTP removal passed", flush=True)
    regular = page.evaluate("state.active_workspace_id")
    page.evaluate(
        "send('NewWorkspace',{name:'Private fixture',is_incognito:true,icon:'lock'})"
    )
    page.wait_for_function("privateTrustWorkspace()")
    page.evaluate("openSettings('trust')")
    page.locator("#trust-private-note").wait_for()
    assert (
        page.locator(
            "#trust-launchers button:enabled,#trust-rules :is(input,button,select):enabled"
        ).count()
        == 0
    )
    page.evaluate("id=>send('SwitchWorkspace',{id})", regular)
    page.wait_for_function("!privateTrustWorkspace()")
    page.locator("#trust-private-note").wait_for(state="hidden")
    assert page.locator("#trust-http input").is_enabled()
    print("Private-workspace trust controls passed", flush=True)


def run(root, server, pw):
    settings = {"downloads": {"default_folder": str(root), "ask_where_to_save": False}}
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
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}",
    )
    proc = subprocess.Popen([EXE, "--new-window"], env=env)
    try:
        for _ in range(300):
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
        page = browser.contexts[0].pages[0]
        page.on("pageerror", lambda err: print(str(err)[:200]))
        try:
            browser.new_browser_cdp_session().send(
                "Browser.setDownloadBehavior", {"behavior": "default"}
            )
            exercise(page, root, server, env)
        except Exception:
            print(
                [
                    s[-180:]
                    for s in (root / "ventus.log")
                    .read_text(encoding="utf8", errors="replace")
                    .splitlines()
                    if "ventus::dl" in s or "hello.jar" in s
                ][-10:]
            )
            print("Fixture requests", server.seen)
            print(
                "Last state",
                page.evaluate(
                    "[state.active_url,state.trust,state.downloads?.map(d=>d.status)]"
                ),
            )
            raise
    finally:
        proc.terminate()
        proc.wait(timeout=10)


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile,
        sync_playwright() as pw,
    ):
        root = Path(profile)
        (root / "Test.java").write_text(
            "import java.nio.file.*; class Test {public static void main(String[] args) throws Exception {"
            "Files.writeString(Path.of(Test.class.getProtectionDomain().getCodeSource().getLocation().toURI())"
            '.resolveSibling("ran.txt"), "OK");}}'
        )
        # This records the JNLP handoff. It never starts the user's Web Start installation.
        (root / "receiver.rs").write_text(
            "fn main(){ let args:Vec<String>=std::env::args().collect(); assert_eq!(args.len(),2);"
            'std::fs::write(std::env::current_exe().unwrap().with_file_name("received.txt"), &args[1]).unwrap(); }'
        )
        subprocess.run(
            ["rustc", "receiver.rs", "-o", "javaws.exe"], cwd=root, check=True
        )
        subprocess.run(["javac", "Test.java"], cwd=root, check=True)
        subprocess.run(
            ["jar", "cfe", "fixture.jar", "Test", "Test.class"], cwd=root, check=True
        )
        with ThreadingHTTPServer(("127.0.0.2", 0), Handler) as server:
            server.jar = (root / "fixture.jar").read_bytes()
            server.seen = []
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(root, server, pw)
            finally:
                server.shutdown()
