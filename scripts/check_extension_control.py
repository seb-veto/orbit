#!/usr/bin/env python3
"""Exercise Rings extension control against a disposable app and local fixtures.

Usage: python3 scripts/check_extension_control.py --bundle /path/to/Rings.app
Add --upgrade-from /path/to/older/Rings.app to test worker registration migration
using the same disposable profile without reinstalling the fixture extension.

Uses the smoke harness's isolated profile and process cleanup. It never attaches
to an existing browser, signs in, or visits a remote test site. A dev/ad-hoc
bundle is required because fixture installation uses the existing dev hook.
"""

from __future__ import annotations

import argparse
import datetime as dt
import http.server
import json
from pathlib import Path
import sys
import tempfile
import threading
import time
import urllib.parse

sys.dont_write_bytecode = True
import smoke_test as smoke


FIXTURE_NAME = "Rings extension control fixture"
MARKER = "rings-control-verified"

CONTROL_PAGE = """<!doctype html><meta charset="utf-8">
<title>Extension control fixture</title>
<style>body{font:20px sans-serif;margin:40px}input,button{font:inherit;padding:12px}</style>
<h1>Extension control fixture</h1>
<label for="field">Fixture field</label><input id="field">
<button id="apply" onclick="document.querySelector('#result').textContent=document.querySelector('#field').value">Apply</button>
<output id="result"></output>
"""

IFRAME_PAGE = """<!doctype html><meta charset="utf-8"><title>External sender fixture</title>
<script>
const fixture = new URLSearchParams(location.search);
chrome.runtime.sendMessage(fixture.get('extensionId'), {type:'CONTROL_EXTERNAL_PROBE'})
  .then(value => parent.postMessage({type:'CONTROL_EXTERNAL_RESULT', value}, '*'))
  .catch(error => parent.postMessage({type:'CONTROL_EXTERNAL_RESULT', error:error.message}, '*'));
</script>
"""

WORKER = """
const describe = sender => ({
  hasTab: sender.tab !== undefined,
  tabId: sender.tab?.id,
  tabUrl: sender.tab?.url,
  windowId: sender.tab?.windowId,
  id: sender.id,
  url: sender.url,
  origin: sender.origin,
  frameId: sender.frameId,
  documentId: sender.documentId,
});
chrome.runtime.onMessage.addListener((message, sender, respond) => {
  if (message?.type === 'CONTROL_INTERNAL_PROBE') respond(describe(sender));
  if (message?.type === 'CONTROL_ASYNC_PROBE') {
    setTimeout(() => respond(describe(sender)), 30);
    return true;
  }
});
chrome.runtime.onMessageExternal.addListener((message, sender, respond) => {
  if (message?.type === 'CONTROL_EXTERNAL_PROBE') respond(describe(sender));
});
chrome.runtime.onConnect.addListener(port => {
  if (port.name !== 'control-port') return;
  const sender = describe(port.sender);
  port.onMessage.addListener(message => {
    if (message?.type === 'CONTROL_PORT_PROBE') port.postMessage(sender);
  });
});
"""

PANEL_SCRIPT = """
window.controlPortProbe = () => new Promise((resolve, reject) => {
  const port = chrome.runtime.connect({name:'control-port'});
  const timer = setTimeout(() => {port.disconnect(); reject(new Error('Port response timed out'));}, 8000);
  port.onMessage.addListener(value => {clearTimeout(timer); port.disconnect(); resolve(value);});
  port.onDisconnect.addListener(() => {
    if (chrome.runtime.lastError) {clearTimeout(timer); reject(new Error(chrome.runtime.lastError.message));}
  });
  port.postMessage({type:'CONTROL_PORT_PROBE'});
});
const embedded = document.createElement('iframe');
embedded.id = 'external-probe';
embedded.src = CONTROL_SITE + '/iframe?extensionId=' + chrome.runtime.id + '&instance=' + crypto.randomUUID();
window.addEventListener('message', event => {
  if (event.source === embedded.contentWindow && event.origin === CONTROL_SITE && event.data?.type === 'CONTROL_EXTERNAL_RESULT') {
    window.controlExternalProbe = event.data;
  }
});
document.body.append(embedded);
"""


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        pages = {
            "/control": CONTROL_PAGE,
            "/iframe": IFRAME_PAGE,
            "/pane": "<!doctype html><title>Rings pane</title><body>Fixture right rail</body>",
        }
        body = pages.get(path, "Not found").encode()
        self.send_response(200 if path in pages else 404)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


class Site:
    def __init__(self):
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True

    def __enter__(self):
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_args):
        self.server.shutdown()
        self.server.server_close()

    def url(self, path):
        return f"http://127.0.0.1:{self.server.server_address[1]}{path}"


def write_fixture(folder, site):
    folder.mkdir()
    manifest = {
        "manifest_version": 3,
        "name": FIXTURE_NAME,
        "version": "1.0.0",
        "permissions": ["tabs", "tabGroups", "sidePanel", "scripting", "debugger"],
        "host_permissions": ["http://127.0.0.1/*"],
        "externally_connectable": {"matches": ["http://127.0.0.1/*"]},
        "background": {"service_worker": "control-worker.js"},
        "action": {"default_title": FIXTURE_NAME},
    }
    (folder / "manifest.json").write_text(json.dumps(manifest))
    (folder / "control-worker.js").write_text(WORKER)
    (folder / "panel.html").write_text(
        '<!doctype html><meta charset="utf-8"><title>Control fixture panel</title>'
        '<body>Control fixture panel<script src="panel.js"></script></body>'
    )
    (folder / "panel.js").write_text(
        "const CONTROL_SITE = " + json.dumps(site.url("")) + ";\n" + PANEL_SCRIPT
    )


class FixtureApp(smoke.App):
    def __init__(self, bundle, scratch, out, site, fixture, startup_timeout):
        self.fixture = fixture
        self.start_url = site.url("/control")
        super().__init__(bundle, scratch, out, smoke.free_port(), startup_timeout,
                         pane_url=site.url("/pane"))

    def launch(self, port):
        # Ignore unrelated inherited developer scenarios in this test process.
        self.environment = {key: value for key, value in self.environment.items()
                            if not key.startswith("ORBIT_DEV_")}
        self.environment.update({
            "ORBIT_DEV_BACKGROUND": "1",
            "ORBIT_DEV_COMMANDS": "1",
            "ORBIT_DEV_OPEN": self.start_url,
        })
        # An upgrade run retains the installed extension and its Chromium worker
        # registration. Reinstalling it would hide the cache-migration bug.
        if self.launches == 0:
            self.environment["ORBIT_DEV_EXTENSION"] = str(self.fixture)
        super().launch(port)


class Checks:
    def __init__(self):
        self.rows = []

    def run(self, name, action):
        started = time.monotonic()
        try:
            detail = action()
            row = {"check": name, "status": "passed", "detail": detail}
        except Exception as error:
            row = {"check": name, "status": "failed", "error": str(error)}
        row["seconds"] = round(time.monotonic() - started, 3)
        self.rows.append(row)
        print(json.dumps(row), flush=True)
        return row["status"] == "passed"


def require(condition, message):
    if not condition:
        raise smoke.Failed(message)


def wait_target(ctx, predicate, label, timeout=20):
    target = smoke.wait_until(lambda: next((t for t in ctx.targets() if predicate(t)), None), timeout, .15)
    require(target, f"No {label} target after {timeout}s")
    return target


def attach_worker(ctx):
    def find():
        for target in ctx.targets():
            if target.get("type") != "service_worker" or not target.get("url", "").startswith("chrome-extension://"):
                continue
            page = None
            try:
                page = ctx.attach(target)
                identity = page.eval("({name:chrome.runtime.getManifest().name,"
                                     "current:location.href===chrome.runtime.getURL("
                                     "chrome.runtime.getManifest().background.service_worker)})")
                # During an upgrade Chromium may briefly expose the old active
                # worker while the host starts the new manifest registration.
                if identity.get("name") == FIXTURE_NAME and identity.get("current"):
                    return page
            except (smoke.Failed, OSError):
                pass
            if page is not None:
                page.close()
        return None
    worker = smoke.wait_until(find, 20, .25)
    require(worker, "The fixture extension service worker did not start")
    return worker


def external_probe(page):
    result = smoke.wait_until(lambda: page.peek("window.controlExternalProbe || null"), 15, .15)
    require(result, "The iframe's external message did not receive a response")
    require(not result.get("error"), result.get("error"))
    return result["value"]


def expect_sender(value, has_tab, origin, path, frame=False, extension_id=None):
    require(value.get("hasTab") is has_tab, f"sender.tab classification: {value}")
    require(value.get("origin") == origin, f"sender.origin was not preserved: {value}")
    require(urllib.parse.urlsplit(value.get("url", "")).path == path,
            f"sender.url was not preserved: {value}")
    require(bool(value.get("documentId")), f"sender.documentId missing: {value}")
    require(isinstance(value.get("frameId"), int), f"sender.frameId missing: {value}")
    require((value["frameId"] > 0) if frame else value["frameId"] == 0,
            f"sender.frameId changed: {value}")
    if extension_id is not None:
        require(value.get("id") == extension_id, f"sender.id changed: {value}")
    if has_tab:
        require(isinstance(value.get("tabId"), int), f"sender.tab.id missing: {value}")
    return value


def worker_registration(ctx):
    worker = attach_worker(ctx)
    latest = {}
    def active_registration():
        nonlocal latest
        latest = worker.eval("({extensionId:chrome.runtime.id,scriptUrl:location.href,"
                             "activeScriptUrl:self.registration.active?.scriptURL,"
                             "waitingScriptUrl:self.registration.waiting?.scriptURL,"
                             "installingScriptUrl:self.registration.installing?.scriptURL,"
                             "workerPath:chrome.runtime.getManifest().background.service_worker,"
                             "version:chrome.runtime.getManifest().version})")
        return latest if latest.get("activeScriptUrl") == latest.get("scriptUrl") else None
    # A newly visible target may only be the WAITING worker. Native extension
    # messaging is routed through the ACTIVE registration, so observe both.
    return smoke.wait_until(active_registration, 10, .15) or latest


def verify_upgrade(before, after):
    require(before["extensionId"] == after["extensionId"], "Upgrade changed the extension identity")
    require(before["version"] == after["version"], "Upgrade changed the extension version")
    require(before["scriptUrl"] != after["scriptUrl"],
            f"Upgrade retained the cached worker URL: {before['scriptUrl']}")
    require(after["scriptUrl"].endswith("/" + after["workerPath"]),
            f"The running worker disagrees with the new manifest: {after}")
    require(before.get("activeScriptUrl") == before["scriptUrl"],
            f"The legacy worker was not active before upgrade: {before}")
    require(after.get("activeScriptUrl") == after["scriptUrl"],
            f"The new worker is visible but is not the active registration: {after}")
    return {"before": before, "after": after, "fixtureReinstalled": False}


def run_controls(ctx, site, checks, main_url=None):
    main_url = main_url or site.url("/control")
    worker = attach_worker(ctx)
    extension_id = worker.eval("chrome.runtime.id")
    extension_origin = "chrome-extension://" + extension_id
    panel_url = extension_origin + "/panel.html"
    main_target = wait_target(ctx, lambda t: t.get("url") == main_url, "main fixture")
    main_page = ctx.attach(main_target)
    require(smoke.wait_until(lambda: main_page.peek("document.readyState") == "complete", 10),
            "The local fixture page did not finish loading")
    def known_main_tab():
        try:
            tab = worker.eval(
                "chrome.tabs.query({}).then(tabs=>tabs.find(tab=>tab.active && tab.url===" + json.dumps(main_url) + "))",
                await_promise=True, timeout=5,
            )
            return tab if tab and tab.get("active") else None
        except (smoke.Failed, OSError):
            return None
    main_tab = smoke.wait_until(known_main_tab, 15, .15)
    require(main_tab, "The local fixture is not the active main tab")
    main_id = main_tab["id"]
    window_id = main_tab["windowId"]
    panel_target = panel = None
    def open_tab_panel():
        nonlocal panel_target, panel
        # Claude configures a tab-specific path and immediately opens it. There
        # is deliberately no manifest default and no await between these calls.
        launched = worker.eval("""(async()=>{
          if (chrome.runtime.getManifest().side_panel?.default_path) {
            throw new Error('A manifest default would hide the panel ordering race');
          }
          const tabId = MAIN_ID;
          const configured = chrome.sidePanel.setOptions({tabId,path:'panel.html',enabled:true});
          const opened = chrome.sidePanel.open({tabId});
          await Promise.all([configured, opened]);
          return {tabId,path:'panel.html',manifestDefault:false,awaitBetweenCalls:false};
        })()""".replace("MAIN_ID", str(main_id)), await_promise=True, gesture=True)
        panel_target = wait_target(ctx, lambda t: t.get("url") == panel_url, "tab-specific side panel")
        panel = ctx.attach(panel_target)
        require(smoke.wait_until(lambda: panel.peek("typeof window.controlPortProbe") == "function", 10),
                "The tab-specific panel fixture script did not start")
        return launched
    if not checks.run("tab-specific-unawaited-sidepanel-launch", open_tab_panel):
        return

    def internal(page, asynchronous=False):
        kind = "CONTROL_ASYNC_PROBE" if asynchronous else "CONTROL_INTERNAL_PROBE"
        return page.eval("chrome.runtime.sendMessage({type:" + json.dumps(kind) + "})", await_promise=True)

    checks.run("sidepanel-message-sender", lambda: expect_sender(
        internal(panel), False, extension_origin, "/panel.html", extension_id=extension_id))
    checks.run("sidepanel-async-response", lambda: expect_sender(
        internal(panel, True), False, extension_origin, "/panel.html", extension_id=extension_id))
    checks.run("sidepanel-port-sender", lambda: expect_sender(
        panel.eval("window.controlPortProbe()", await_promise=True), False,
        extension_origin, "/panel.html", extension_id=extension_id))
    checks.run("sidepanel-external-iframe-sender", lambda: expect_sender(
        external_probe(panel), False, site.url(""), "/iframe", frame=True))

    # Same URL is intentional: URL matching alone must never confer panel status.
    ordinary = worker.eval("chrome.tabs.create({url:" + json.dumps(panel_url) + ",active:false})", await_promise=True)
    ordinary_target = wait_target(ctx, lambda t: t.get("url") == panel_url and t.get("id") != panel_target["id"],
                                  "ordinary extension tab")
    ordinary_page = ctx.attach(ordinary_target)
    require(smoke.wait_until(lambda: ordinary_page.peek("typeof window.controlPortProbe") == "function", 10),
            "The ordinary extension tab fixture did not start")
    checks.run("ordinary-extension-tab-message-sender", lambda: expect_sender(
        internal(ordinary_page), True, extension_origin, "/panel.html", extension_id=extension_id))
    checks.run("ordinary-extension-tab-port-sender", lambda: expect_sender(
        ordinary_page.eval("window.controlPortProbe()", await_promise=True), True,
        extension_origin, "/panel.html", extension_id=extension_id))
    checks.run("ordinary-extension-tab-external-iframe-sender", lambda: expect_sender(
        external_probe(ordinary_page), True, site.url(""), "/iframe", frame=True))
    worker.eval("chrome.tabs.remove(" + str(ordinary["id"]) + ")", await_promise=True)
    worker.eval("chrome.tabs.update(" + str(main_id) + ",{active:true})", await_promise=True)

    def external_from(page, path):
        value = page.eval("chrome.runtime.sendMessage(" + json.dumps(extension_id)
                          + ",{type:'CONTROL_EXTERNAL_PROBE'})", await_promise=True)
        return expect_sender(value, True, site.url(""), path)
    checks.run("main-web-tab-external-sender", lambda: external_from(main_page, "/control"))
    pane_target = wait_target(ctx, lambda t: t.get("url") == site.url("/pane"), "right rail")
    pane = ctx.attach(pane_target)
    checks.run("right-rail-external-sender", lambda: external_from(pane, "/pane"))

    def target_selection():
        result = worker.eval("Promise.all([chrome.tabs.query({}),chrome.tabs.query({active:true,currentWindow:true})])"
                             ".then(([all,active])=>({all,active}))", await_promise=True)
        require(not any(t.get("url") == site.url("/pane") for t in result["all"]),
                "The private right rail was exposed as an automation target")
        require([t["id"] for t in result["active"]] == [main_id],
                f"Active tab is not the visible main tab: {result['active']}")
        return {"mainTabId": main_id, "windowId": window_id, "paneExcluded": True}
    checks.run("main-tab-target-selection", target_selection)

    def groups():
        script = """(async()=>{
          const tabId=MAIN_ID;
          const groupId=await chrome.tabs.group({tabIds:[tabId]});
          try {
            await chrome.tabGroups.update(groupId,{title:'Control fixture',color:'blue',collapsed:false});
            const group=await chrome.tabGroups.get(groupId);
            const tab=await chrome.tabs.get(tabId);
            const members=await chrome.tabs.query({groupId});
            const queried=await chrome.tabGroups.query({windowId:WINDOW_ID,title:'Control fixture',color:'blue',collapsed:false});
            return {groupId,group,tabGroupId:tab.groupId,members:members.map(t=>t.id),queried:queried.map(g=>g.id)};
          } finally {await chrome.tabs.ungroup([tabId]);}
        })()""".replace("MAIN_ID", str(main_id)).replace("WINDOW_ID", str(window_id))
        result = worker.eval(script, await_promise=True)
        gid = result["groupId"]
        require(isinstance(gid, int) and gid >= 0, f"Invalid group ID: {result}")
        require(result["tabGroupId"] == gid, f"tabs.get lost group membership: {result}")
        require(result["members"] == [main_id], f"tabs.query group filter is incorrect: {result}")
        require(result["queried"] == [gid], f"tabGroups.query filter is incorrect: {result}")
        require(result["group"].get("windowId") == window_id and result["group"].get("title") == "Control fixture"
                and result["group"].get("color") == "blue" and result["group"].get("collapsed") is False,
                f"Group properties did not round trip: {result}")
        after = worker.eval("Promise.all([chrome.tabs.get(" + str(main_id) + "),"
                            + "chrome.tabGroups.get(" + str(gid) + ").then(()=>false,()=>true)])"
                            + ".then(([tab,gone])=>({groupId:tab.groupId,gone}))", await_promise=True)
        require(after == {"groupId": -1, "gone": True}, f"Final ungroup did not remove the empty group: {after}")
        return result
    checks.run("tab-group-membership-and-lifecycle", groups)

    def operate():
        script = """(async()=>{
          const tabId=MAIN_ID;
          const read=await chrome.scripting.executeScript({target:{tabId},func:()=>document.querySelector('h1').textContent});
          const target={tabId};
          await chrome.debugger.attach(target,'1.3');
          try {
            const click=async selector=>{
              const expression='(()=>{const b=document.querySelector('+JSON.stringify(selector)+').getBoundingClientRect();return {x:b.x+b.width/2,y:b.y+b.height/2}})()';
              const answer=await chrome.debugger.sendCommand(target,'Runtime.evaluate',{expression,returnByValue:true});
              const {x,y}=answer.result.value;
              await chrome.debugger.sendCommand(target,'Input.dispatchMouseEvent',{type:'mousePressed',x,y,button:'left',buttons:1,clickCount:1});
              await chrome.debugger.sendCommand(target,'Input.dispatchMouseEvent',{type:'mouseReleased',x,y,button:'left',buttons:0,clickCount:1});
            };
            await click('#field');
            await chrome.debugger.sendCommand(target,'Input.insertText',{text:MARKER_VALUE});
            await click('#apply');
            return {read:read[0].result};
          } finally {await chrome.debugger.detach(target);}
        })()""".replace("MAIN_ID", str(main_id)).replace("MARKER_VALUE", json.dumps(MARKER))
        # Do not let the test's inspector compete with the extension debugger.
        main_page.close()
        result = worker.eval(script, await_promise=True, timeout=20)
        observed_page = ctx.attach(main_target)
        observed = observed_page.eval("({field:document.querySelector('#field').value,result:document.querySelector('#result').textContent})")
        require(result["read"] == "Extension control fixture", f"scripting read the wrong page: {result}")
        require(observed == {"field": MARKER, "result": MARKER}, f"Click/type did not affect the main tab: {observed}")
        return {"read": result["read"], "observed": observed}
    checks.run("native-extension-read-click-type", operate)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", required=True, type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--upgrade-from", type=Path,
                        help="first register the fixture worker with this older bundle, then upgrade the same disposable profile")
    parser.add_argument("--startup-timeout", type=int, default=60)
    args = parser.parse_args(argv)
    out = args.out or Path(__file__).resolve().parents[1] / "target" / "extension-control" / dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out = out.resolve()
    require((args.bundle / "Contents/Info.plist").is_file(), "--bundle must name a built macOS app")
    if args.upgrade_from:
        require((args.upgrade_from / "Contents/Info.plist").is_file(), "--upgrade-from must name an older built macOS app")
    require(not smoke.screen_is_locked(), "Unlock the Mac before running this integration fixture")
    require(not (out / "results.json").exists(), "Choose a fresh --out directory to preserve prior receipts")
    out.mkdir(parents=True, exist_ok=True)
    checks = Checks()
    app = ctx = None
    with tempfile.TemporaryDirectory(prefix="rings-extension-control-") as temporary:
        scratch = Path(temporary)
        with Site() as site:
            fixture = scratch / "extension"
            write_fixture(fixture, site)
            try:
                app = FixtureApp(args.upgrade_from or args.bundle, scratch, out, site, fixture, args.startup_timeout)
                reason = app.wait_for_page(args.startup_timeout)
                require(not reason, reason)
                ctx = smoke.Context(app.port, site, app.downloads, app.process, log=out / "app.log", app=app)
                if args.upgrade_from:
                    before = worker_registration(ctx)
                    print(json.dumps({"phase": "legacy-worker-registered", "registration": before}), flush=True)
                    ctx.finish_check()
                    app.stop()
                    # Same disposable profile, same installed extension, same
                    # Chromium cache. Only the executable changes.
                    app.bundle = args.bundle.resolve()
                    app.executable = smoke.bundle_executable(app.bundle)
                    app.start_url = site.url("/control?phase=upgraded")
                    app.log = open(out / "app.log", "ab")
                    app.launch(smoke.free_port())
                    reason = app.wait_for_page(args.startup_timeout)
                    require(not reason, reason)
                    ctx = smoke.Context(app.port, site, app.downloads, app.process, log=out / "app.log", app=app)
                    after = worker_registration(ctx)
                    checks.run("persisted-worker-registration-upgrade", lambda: verify_upgrade(before, after))
                run_controls(ctx, site, checks, main_url=app.start_url)
            except Exception as error:
                row = {"check": "fixture-setup-or-continuation", "status": "failed", "error": str(error)}
                checks.rows.append(row)
                print(json.dumps(row), flush=True)
            finally:
                if ctx:
                    ctx.finish_check()
                if app:
                    app.stop()
    report = {"bundle": str(args.bundle.resolve()),
              "upgrade_from": str(args.upgrade_from.resolve()) if args.upgrade_from else None,
              "checks": checks.rows,
              "passed": bool(checks.rows) and all(row["status"] == "passed" for row in checks.rows)}
    (out / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"passed": report["passed"], "results": str(out / "results.json")}), flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
