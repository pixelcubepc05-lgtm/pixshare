"""Needs a build with --features test-hooks. Drives the PixShare window from inside its page (Chrome DevTools protocol), never the real mouse/keyboard.
Usage: window_test.py <pixshare.exe> <e2e_view.py> <screenshot dir>"""
import asyncio, base64, json, os, subprocess, sys, time
import aiohttp

exe, viewer, shots = sys.argv[1:4]
fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what, flush=True)
    if not ok: fails.append(what)

async def main():
    env = dict(os.environ, PIXSHARE_TEST_DEVTOOLS_PORT="9333",
               APPDATA=shots)  # never the real settings or web view folder
    app = subprocess.Popen([exe, "--host", "127.0.0.1", "--port", "47815", "--name", "Window Test", "--test-pattern"],
                           env=env, stdout=subprocess.DEVNULL, stderr=open(os.path.join(shots, "app.log"), "w"))
    try:
        async with aiohttp.ClientSession() as http:
            page = None
            for _ in range(60):
                try:
                    tabs = await (await http.get("http://127.0.0.1:9333/json")).json()
                    page = next((t for t in tabs if "pixshare" in t.get("url", "")), None)
                    if page: break
                except aiohttp.ClientError:
                    pass
                await asyncio.sleep(0.5)
            check(page is not None, f"the window opened ({page and page['url']})")
            if not page:
                try:
                    print("DevTools list:", await (await http.get("http://127.0.0.1:9333/json")).text())
                except aiohttp.ClientError as e:
                    print("DevTools port not answering:", e)
                print("app still running:", app.poll() is None)
                app.kill(); time.sleep(1)
                print("app log:", open(os.path.join(shots, "app.log"), errors="replace").read()[-1500:])
                return
            async with http.ws_connect(page["webSocketDebuggerUrl"], max_msg_size=0) as ws:
                n = 0
                async def cdp(method, **params):
                    nonlocal n; n += 1; me = n
                    await ws.send_json({"id": me, "method": method, "params": params})
                    async for m in ws:
                        d = json.loads(m.data)
                        if d.get("id") == me: return d.get("result", {})
                async def js(expr):
                    r = await cdp("Runtime.evaluate", expression=expr, awaitPromise=True, returnByValue=True)
                    return r.get("result", {}).get("value")
                await asyncio.sleep(2)
                s = await js("window.pywebview.api.state()")
                check(isinstance(s, dict) and s["me"]["name"] == "Window Test", "the page talks to the app (state)")
                check(await js("document.getElementById('meName').textContent") == "Window Test", "the window shows this PC's name")
                check(await js("document.getElementById('verCard').textContent") == "PixShare (from source)", "the window shows it is a source build (never updates)")
                check(await js("window.pywebview.api.nope().then(()=>'no', e=>'refused')") == "refused", "unknown calls are refused")
                left = await js("location.href='https://example.com'; new Promise(r=>setTimeout(()=>r(location.href),1500))")
                check(left is not None and "pixshare" in left, f"the window can't be sent to another website ({left})")
                shot = await cdp("Page.captureScreenshot")
                open(os.path.join(shots, "window_idle.png"), "wb").write(base64.b64decode(shot["data"]))

                v = await asyncio.create_subprocess_exec(sys.executable, viewer, "http://127.0.0.1:47815", "--seconds", "3",
                                                         stdout=asyncio.subprocess.PIPE)
                shown = False
                for _ in range(40):
                    if await js("document.getElementById('reqName').textContent") == "E2E viewer" and \
                       await js("getComputedStyle(document.getElementById('allow')).display !== 'none' && document.getElementById('allow').offsetParent !== null"):
                        shown = True; break
                    await asyncio.sleep(0.25)
                check(shown, "the Allow box shows who is asking")
                shot = await cdp("Page.captureScreenshot")
                open(os.path.join(shots, "window_request.png"), "wb").write(base64.b64decode(shot["data"]))
                await asyncio.sleep(1.3)  # the box ignores clicks for its first second (no accidental Allow)
                await js("document.getElementById('allow').click()")
                out = (await v.communicate())[0].decode()
                check("ALL PASSED" in out, "after Allow the viewer gets the picture")
                if "ALL PASSED" not in out: print(out[-600:])
    finally:
        app.kill()
    print("\nALL PASSED" if not fails else f"\n{len(fails)} FAILED")
    sys.exit(1 if fails else 0)

asyncio.run(main())
