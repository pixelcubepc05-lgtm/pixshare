"""The self-updater, end to end, on this PC only (127.0.0.1, a temporary folder, a fake GitHub release).

Usage: python update_test.py <pixshare.exe built with --features test-hooks and PIXSHARE_VERSION=2.0.0-beta.1>

1. A tampered download (wrong fingerprint) is refused and the installed copy is left alone.
2. A good one: Install downloads it, runs its self-test, swaps the files and restarts; the restarted copy
   says "updated" and has removed PixShare.old.exe.
The window is driven from inside its page (DevTools protocol), never with the real mouse or keyboard.
"""
import asyncio
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import aiohttp

build = Path(sys.argv[1]).resolve()
failures = []


def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what, flush=True)
    if not ok:
        failures.append(what)


class Release(BaseHTTPRequestHandler):
    exe = b""
    sha = ""

    def do_GET(self):
        base = f"http://127.0.0.1:{self.server.server_port}"
        if self.path == "/api":
            body = json.dumps({"tag_name": "v2.0.0", "draft": False, "prerelease": False, "assets": [
                {"name": "PixShare.exe", "browser_download_url": f"{base}/PixShare.exe"},
                {"name": "PixShare.exe.sha256", "browser_download_url": f"{base}/PixShare.exe.sha256"}]}).encode()
        elif self.path == "/PixShare.exe":
            body = Release.exe
        elif self.path == "/PixShare.exe.sha256":
            body = f"{Release.sha}  PixShare.exe\n".encode()
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


async def page(http, wait=40):
    for _ in range(wait * 2):
        try:
            tabs = await (await http.get("http://127.0.0.1:9334/json")).json()
            p = next((t for t in tabs if "pixshare.localhost" in t.get("url", "")), None)
            if p:
                return p
        except aiohttp.ClientError:
            pass
        await asyncio.sleep(0.5)
    return None


async def evaluate(http, expr):
    p = await page(http)
    async with http.ws_connect(p["webSocketDebuggerUrl"]) as ws:
        await ws.send_json({"id": 1, "method": "Runtime.evaluate",
                            "params": {"expression": expr, "awaitPromise": True, "returnByValue": True}})
        async for m in ws:
            d = json.loads(m.data)
            if d.get("id") == 1:
                return d.get("result", {}).get("result", {}).get("value")


async def wait_for(http, expr, seconds):
    end = time.time() + seconds
    while time.time() < end:
        try:
            v = await evaluate(http, expr)
            if v:
                return v
        except (aiohttp.ClientError, TypeError):
            pass
        await asyncio.sleep(0.5)
    return None


def pixshare_running(folder):
    out = subprocess.run(["powershell", "-NoProfile", "-Command",
                          f"Get-Process | Where-Object {{ $_.Path -like '{folder}\\*' }} | Select-Object -ExpandProperty Id"],
                         capture_output=True, text=True).stdout.split()
    return [int(x) for x in out]


async def main():
    folder = Path(tempfile.mkdtemp(prefix="pixshare-update-test-"))
    installed = folder / "PixShare.exe"
    shutil.copy(build, installed)
    data = build.read_bytes()
    Release.exe = data
    server = ThreadingHTTPServer(("127.0.0.1", 0), Release)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, PIXSHARE_TEST_UPDATE_API=f"http://127.0.0.1:{server.server_port}/api",
               WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9334",
               APPDATA=str(folder / "appdata"))  # never the real settings or web view folder
    args = [str(installed), "--host", "127.0.0.1", "--port", "47814", "--test-pattern"]
    try:
        async with aiohttp.ClientSession() as http:
            # 1. tampered download
            Release.sha = "0" * 64
            app = subprocess.Popen(args, env=env)
            up = await wait_for(http, "window.pywebview.api.state().then(s => s.update)", 40)
            check(bool(up) and up["version"] == "2.0.0", f"the update is offered ({up})")
            check(await evaluate(http, "window.pywebview.api.state().then(s => s.version)") == "2.0.0-beta.1",
                  "it knows its own version")
            await evaluate(http, "window.pywebview.api.install_update()")
            status = await wait_for(http, "window.pywebview.api.state().then(s => s.update && s.update.status"
                                          " && s.update.status.startsWith('Update failed') && s.update.status)", 30)
            check(bool(status) and "fingerprint" in status, f"a tampered download is refused ({status})")
            check(installed.read_bytes() == data and not (folder / "PixShare.new.exe").exists()
                  and not (folder / "PixShare.old.exe").exists(), "the installed copy is untouched")
            app.kill()
            app.wait()

            # 2. good download
            Release.sha = hashlib.sha256(data).hexdigest()
            app = subprocess.Popen(args, env=env)
            await wait_for(http, "window.pywebview.api.state().then(s => s.update)", 40)
            await evaluate(http, "window.pywebview.api.install_update()")
            try:
                app.wait(90)
                check(True, "after its checks the old copy closes")
            except subprocess.TimeoutExpired:
                check(False, "after its checks the old copy closes")
            await asyncio.sleep(1)
            updated = await wait_for(http, "window.pywebview.api.state().then(s => s.updated)", 40)
            check(updated is True, "the new copy started by itself and says it was updated")
            check(not list(folder.glob("PixShare.old*.exe")), "it removed the old copy")
            check(installed.exists() and not (folder / "PixShare.new.exe").exists(), "PixShare.exe is in place")
    finally:
        for pid in pixshare_running(folder):
            subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True)
        server.shutdown()
        time.sleep(1)
        shutil.rmtree(folder, ignore_errors=True)
    print("\nALL PASSED" if not failures else f"\n{len(failures)} FAILED")
    sys.exit(1 if failures else 0)


asyncio.run(main())
