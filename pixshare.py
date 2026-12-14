"""PixShare: see who in the office has PixShare open, ask to view their screen, and approve who views yours.

Run:  python pixshare.py [--port 47800] [--name "My PC"]
Every PC runs the same app. Nobody sees a screen until its owner presses Allow.
"""
import argparse
import asyncio
import base64
import ctypes
import io
import ipaddress
import json
import os
import secrets
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib.parse import quote

import numpy as np
from aiohttp import web
from aiortc import RTCConfiguration, RTCPeerConnection, RTCRtpSender, RTCSessionDescription

import control  # remote control: a viewer's mouse and keys on this PC (Windows)
import screen_share_rtc as rtc  # capture + WebRTC tracks (Screen, Sound, ScreenTrack, SoundTrack)
from updater import Updater

MAC = sys.platform == "darwin"
if MAC:
    import mac
    from mac import Overlay
else:
    from overlay import Overlay

APP_PORT = 47800        # TCP: viewer page and offers
DISCOVERY_PORT = 47801  # UDP broadcast: "I'm online"
ASK_SECONDS = 30        # a request nobody answers is declined
COOLDOWN = 30           # after a Deny or no answer, that address waits this long before asking again
MAX_WAITING = 5         # requests on screen at once (a flood of them can't bury the owner)
HEIGHTS = (2160, 1440, 1080, 720, 540, 360)  # quality choices in the viewer
FPS_CHOICES = (60, 30, 24, 15, 10)
MAX_MARKS_BYTES = 8 * 1024 * 1024  # a see-through picture of a viewer's marks
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
MAC_NO_CAPTURE = ("Viewers only see your desktop picture. Allow PixShare in System Settings > Privacy & Security > "
                  "Screen Recording, then quit and reopen PixShare.")
PEER_TIMEOUT = 6        # a PC that stops announcing disappears from the list
HERE = Path(getattr(sys, "_MEIPASS", Path(__file__).parent))  # files bundled into the exe live in _MEIPASS
SETTINGS = (Path.home() / "Library" / "Application Support" if MAC else Path(os.environ.get("APPDATA", Path.home()))) \
    / "PixShare" / "settings.json"


def load_name():
    try:
        return json.loads(SETTINGS.read_text(encoding="utf-8"))["name"]
    except (OSError, ValueError, KeyError):
        return os.environ.get("COMPUTERNAME", "My PC").title()


def save_name(name):
    SETTINGS.parent.mkdir(parents=True, exist_ok=True)
    SETTINGS.write_text(json.dumps({"name": name}), encoding="utf-8")


def clean_name(value):
    return " ".join(str(value or "").split())[:40]  # names come from the network: one short line only


class Backend:
    def __init__(self, port=APP_PORT, name=None, host="0.0.0.0", discover=True):
        self.port, self.host, self.discover = port, host, discover  # tests use 127.0.0.1: no firewall prompt
        self.cooldown = {}  # ip -> time it may ask again
        self.firewall = None  # {"rules", "public"} on the installed Windows app, checked in the background
        self.id = secrets.token_hex(4)  # tells our own beacons apart from other PCs' (two copies can share an IP)
        self.name = name or load_name()
        self.peers = {}     # id -> {id, name, ip, port, seen}
        self.requests = {}  # rid -> {rid, name, ip, at, future}
        self.viewers = {}   # vid -> {vid, name, ip, since, pc}
        self._overlay = None  # the see-through layer showing viewers' marks, made on first use
        self.reviews = []  # finished pictures (this screen + a viewer's marks): {fid, name, ip, at, comments, path}
        self.loop = None
        self.error = None
        self.on_request = lambda: None  # the window sets this to pop itself to the front
        self.hotkey = ""  # the hide shortcut's name, once it is ours
        self.controller = None  # vid of the one viewer allowed to use this PC's mouse and keyboard
        self.injector = control.Injector() if control.available else None

    # ---------- start ----------
    def start(self):
        ready = threading.Event()
        threading.Thread(target=self._serve, args=(ready,), daemon=True).start()
        ready.wait(15)
        if not self.error and self.discover:
            threading.Thread(target=self._announce, daemon=True).start()
            threading.Thread(target=self._listen, daemon=True).start()

    def _serve(self, ready):
        self.loop = asyncio.new_event_loop()
        asyncio.set_event_loop(self.loop)
        app = web.Application(client_max_size=MAX_MARKS_BYTES + 64 * 1024,  # default 1 MB is too small for a 4K marks PNG
                              middlewares=[guard])
        app.router.add_get("/view", self.view_page)
        app.router.add_post("/offer", self.offer)
        app.router.add_post("/bye", self.bye)
        app.router.add_post("/settings", self.settings)
        app.router.add_post("/annotate", self.annotate)
        app.router.add_post("/snapshot", self.snapshot)
        app.router.add_get("/status", self.status)
        app.router.add_post("/control", self.ask_control)
        app.router.add_post("/control/stop", self.leave_control)
        # handler_cancellation: a viewer who gives up while waiting takes their request off the owner's screen
        runner = web.AppRunner(app, handler_cancellation=True, access_log=None)
        try:
            self.loop.run_until_complete(runner.setup())
            self.loop.run_until_complete(web.TCPSite(runner, self.host, self.port).start())
        except OSError as e:
            self.error = f"Port {self.port} is busy. Is PixShare already open? ({e.strerror or e})"
            ready.set()
            return
        ready.set()
        self.loop.run_forever()

    # ---------- discovery ----------
    def _announce(self):
        while True:
            beacon = json.dumps({"app": "pixshare", "v": 1, "id": self.id, "name": self.name, "port": self.port})
            try:
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
                    s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
                    s.bind((rtc.lan_ip(), 0))  # send on the office network, not a VPN or virtual adapter
                    s.sendto(beacon.encode(), ("255.255.255.255", DISCOVERY_PORT))
            except OSError:
                pass  # network down: try again next round
            time.sleep(2)

    def _listen(self):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)  # lets two copies on one PC both listen
        s.bind(("", DISCOVERY_PORT))
        while True:
            data, (ip, _) = s.recvfrom(2048)
            try:
                m = json.loads(data)
                if m.get("app") != "pixshare" or m["id"] == self.id:
                    continue
                port = int(m["port"])
                if not 0 < port < 65536:
                    continue
                self.peers[str(m["id"])] = {"id": str(m["id"]), "name": clean_name(m["name"]) or ip, "ip": ip,
                                            "port": port, "seen": time.time()}
            except (ValueError, KeyError, TypeError, AttributeError):
                continue  # not one of ours, or garbled

    # ---------- LAN routes ----------
    async def view_page(self, request):
        page = (HERE / "viewer.html").read_text(encoding="utf-8")
        owner = json.dumps(self.name).replace("<", "\\u003c")  # safe inside <script>
        return web.Response(text=page.replace("/*OWNER*/\"\"", owner), content_type="text/html")

    async def offer(self, request):
        try:
            params = await request.json()
            sdp, kind = str(params["sdp"]), str(params["type"])
        except (ValueError, KeyError, TypeError):
            raise web.HTTPBadRequest(text="bad offer")
        name = clean_name(params.get("name")) or "Someone"
        allow, reason = await self._ask(name, request.remote, "view")
        if not allow:
            return web.json_response({"error": reason}, status=403)

        if rtc.screen is None:  # capture starts with the first viewer ever, never before
            if MAC:
                mac.can_capture()  # asks for Screen Recording the first time
            rtc.screen, rtc.sound = rtc.Screen(), rtc.Sound()
        pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))  # LAN only: no outside STUN servers
        vid = secrets.token_hex(8)  # also the viewer's secret for /bye
        self.viewers[vid] = {"vid": vid, "name": name, "ip": request.remote, "since": time.time(), "pc": pc}
        self._update_capture()

        @pc.on("connectionstatechange")
        async def on_state():
            if pc.connectionState in ("failed", "closed"):
                await self.drop(vid)

        @pc.on("datachannel")
        def on_channel(ch):
            if ch.label != "control":
                return

            @ch.on("message")
            def on_input(m):
                # bound to this viewer's vid: input counts only while the owner has given THEM control
                if self.controller == vid and not rtc.hidden and self.injector:
                    self.injector.handle(m)

            ch.on("close", lambda: self.controller == vid and self.end_control())

        if rtc.sound.name:
            pc.addTrack(rtc.SoundTrack(rtc.sound))
        track = rtc.ScreenTrack(rtc.screen)
        self.viewers[vid]["track"] = track
        sender = pc.addTrack(track)
        h264 = [c for c in RTCRtpSender.getCapabilities("video").codecs if c.mimeType == "video/H264"]
        next(t for t in pc.getTransceivers() if t.sender == sender).setCodecPreferences(h264)
        await pc.setRemoteDescription(RTCSessionDescription(sdp=sdp, type=kind))
        await pc.setLocalDescription(await pc.createAnswer())
        return web.json_response({"sdp": pc.localDescription.sdp, "type": pc.localDescription.type, "vid": vid,
                                  "screen": screen_size()})  # the viewer draws marks at this size

    async def settings(self, request):
        # The viewer's secret vid is the key, so one viewer can't change another's stream.
        v = self.viewers.get(request.query.get("vid", ""))
        try:
            height, fps = int(request.query["height"]), int(request.query["fps"])
        except (KeyError, ValueError):
            raise web.HTTPBadRequest(text="bad settings")
        if not v or height not in HEIGHTS or fps not in FPS_CHOICES:
            raise web.HTTPBadRequest(text="bad settings")
        v["track"].max_h, v["track"].fps = height, fps
        self._update_capture()
        return web.json_response({"height": height, "fps": fps})

    async def annotate(self, request):
        # Only someone you allowed (and who is still watching) can draw on your screen.
        v = self.viewers.get(request.query.get("vid", ""))
        if not v:
            raise web.HTTPForbidden(text="not viewing")
        form = await request.post()
        image = form.get("image")
        data = image.file.read(MAX_MARKS_BYTES + 1) if hasattr(image, "file") else b""
        # WebP (quick for the browser to make) or PNG (browsers without WebP, like iPhones)
        webp = data[:4] == b"RIFF" and data[8:12] == b"WEBP"
        if not (webp or data.startswith(PNG_MAGIC)) or len(data) > MAX_MARKS_BYTES:
            raise web.HTTPBadRequest(text="not a PNG or WebP")
        try:
            comments = [{"n": int(c["n"]), "text": str(c["text"])[:500]}
                        for c in json.loads(str(form.get("comments") or "[]"))[:50]]
            # decoding a 4K PNG takes a while: off the event loop, which also sends the video
            layer = await self.loop.run_in_executor(None, marks_layer, data, screen_size())
        except Exception:
            raise web.HTTPBadRequest(text="bad marks")
        if still_here := self.viewers.get(request.query["vid"]):  # they may have left while we decoded
            still_here["layer"], still_here["comments"] = layer, comments
            self._show_marks()
        return web.json_response({"hidden": v.get("hidden", False), "onVideo": not self.overlay().excluded})

    async def snapshot(self, request):
        # The finished picture is made HERE, from the full-resolution capture (not the compressed video).
        v = self.viewers.get(request.query.get("vid", ""))
        if not v:
            raise web.HTTPForbidden(text="not viewing")
        if rtc.hidden:  # the real screen must not leave this PC while it's hidden
            return web.json_response({"error": "hidden"}, status=409)
        if not await self.loop.run_in_executor(None, self.make_review, v):
            raise web.HTTPServiceUnavailable(text="no picture yet")
        self.on_request()  # pop the window up with the picture
        return web.json_response({"ok": True})

    async def status(self, request):
        vid = request.query.get("vid", "")
        if vid not in self.viewers:
            raise web.HTTPForbidden(text="not viewing")
        return web.json_response({"hidden": rtc.hidden, "control": "on" if self.controller == vid else
                                  "asking" if self.viewers[vid].get("asking") else "off"})

    async def _ask(self, name, ip, kind, vid=None):
        """Show the owner an Allow/Deny box and wait. Returns (allowed, reason)."""
        now = time.time()
        # one request per address at a time, a pause after No, and a cap: so nobody can flood the owner with boxes
        # until one gets Allowed by accident
        if (self.cooldown.get(ip, 0) > now or len(self.requests) >= MAX_WAITING
                or any(r["ip"] == ip for r in self.requests.values())):
            return False, "wait"
        rid = secrets.token_hex(4)
        future = self.loop.create_future()
        self.requests[rid] = {"rid": rid, "name": name, "ip": ip, "at": time.time(), "future": future, "kind": kind, "vid": vid}
        self.on_request()
        try:
            allow, reason = await asyncio.wait_for(future, ASK_SECONDS), "denied"
        except asyncio.TimeoutError:
            allow, reason = False, "timeout"
        finally:
            self.requests.pop(rid, None)
        if not allow:
            self.cooldown[ip] = time.time() + COOLDOWN
        return allow, reason

    async def ask_control(self, request):
        vid = request.query.get("vid", "")
        v = self.viewers.get(vid)
        if not v:
            raise web.HTTPForbidden(text="not viewing")
        if not self.injector:
            return web.json_response({"error": "unsupported"}, status=501)
        if self.controller == vid:
            return web.json_response({"ok": True})
        if self.controller or rtc.hidden or v.get("asking"):
            return web.json_response({"error": "busy" if self.controller else "hidden" if rtc.hidden else "asking"}, status=409)
        v["asking"] = True
        try:
            allow, reason = await self._ask(v["name"], v["ip"], "control", vid)
        finally:
            v["asking"] = False
        # they may have left, been given... or the owner hid the screen while the box was up
        if allow and vid in self.viewers and not self.controller and not rtc.hidden:
            self.controller = vid
            self._show_marks()  # puts the "is controlling your PC" banner on the owner's screen
            self.on_request()
            return web.json_response({"ok": True})
        return web.json_response({"error": reason if not allow else "busy"}, status=403)

    async def leave_control(self, request):
        if self.controller and self.controller == request.query.get("vid"):
            self.end_control()
        return web.json_response({"ok": True})

    def end_control(self):
        """Take control back (event loop thread). Lets go of any key or button the controller was holding."""
        if self.controller:
            self.controller = None
            self.injector.release_all()
            self._show_marks()

    def make_review(self, v, mine=False):
        """This screen at full resolution + viewer v's marks -> PNG (+ .txt of comments). Returns the fid, or None."""
        if not rtc.screen or rtc.screen.latest is None:
            return None
        frame, fmt = rtc.screen.latest
        fid = secrets.token_hex(4)
        path = review_folder() / f"Review {time.strftime('%Y-%m-%d %H-%M-%S')} {fid}.png"  # never the viewer's name: untrusted
        save_review(frame, fmt, v.get("layer"), path)
        comments = list(v.get("comments", []))
        if comments:
            text = "".join(f"{c['n']}. {c['text']}" + chr(10) for c in comments)
            path.with_suffix(".txt").write_text(f"From: {v['name']} ({v['ip']})" + chr(10) * 2 + text, encoding="utf-8")
        self.reviews.append({"fid": fid, "name": v["name"], "ip": v["ip"], "at": time.time(), "comments": comments, "path": path,
                             "mine": mine})  # mine: the owner saved it, the viewer didn't send it
        return fid

    def overlay(self):
        if not self._overlay:
            self._overlay = Overlay(*screen_size())
        return self._overlay

    def _show_marks(self):
        layers = [v["layer"] for v in self.viewers.values() if v.get("layer") is not None and not v.get("hidden")]
        if self.controller in self.viewers:
            layers.append(control_banner(self.viewers[self.controller]["name"], screen_size(), self.hotkey))
        if layers or self._overlay:
            self.overlay().show(composite(layers) if layers else None)

    async def bye(self, request):
        await self.drop(request.query.get("vid", ""))
        return web.Response(text="ok")

    async def drop(self, vid):
        if self.controller == vid:
            self.end_control()
        v = self.viewers.pop(vid, None)
        if v:
            for s in v["pc"].getSenders():
                if s.track:
                    s.track.stop()
            await v["pc"].close()
            self._show_marks()  # their marks leave with them
        self._update_capture()

    def _update_capture(self):
        rtc.active.set() if self.viewers else rtc.active.clear()  # no viewers: capture nothing
        if rtc.screen:  # capture only as fast as the fastest viewer needs
            rtc.screen.fps = max((v["track"].fps for v in self.viewers.values() if "track" in v), default=rtc.FPS)

    # ---------- called from the window (any thread) ----------
    def answer(self, rid, allow):
        r = self.requests.get(rid)
        if allow and self.controller:
            return  # the controller can click this window too: no new Allows until control ends
        if r and self.loop:
            f = r["future"]
            self.loop.call_soon_threadsafe(lambda: f.done() or f.set_result(bool(allow)))

    def stop_viewer(self, vid):
        if self.loop:
            asyncio.run_coroutine_threadsafe(self.drop(vid), self.loop)

    def hide_marks(self, vid, hidden):
        def apply():
            if vid in self.viewers:
                self.viewers[vid]["hidden"] = bool(hidden)
                self._show_marks()
        if self.loop:
            self.loop.call_soon_threadsafe(apply)

    def set_hidden(self, hidden):
        rtc.hidden = bool(hidden)  # blocks input at once; control itself ends on the event loop
        if rtc.hidden:
            self.stop_control()
        return rtc.hidden

    def stop_control(self):
        if self.loop:
            self.loop.call_soon_threadsafe(self.end_control)

    def rename(self, name):
        name = clean_name(name)
        if name:
            self.name = name
            save_name(name)
        return self.name

    def state(self):
        now = time.time()
        peers = [dict(p) for p in list(self.peers.values()) if now - p["seen"] < PEER_TIMEOUT]
        return {
            "me": {"name": self.name, "ip": rtc.lan_ip(), "port": self.port},
            "hidden": rtc.hidden, "hotkey": self.hotkey,
            "controller": self.controller in self.viewers and self.viewers[self.controller]["name"] or None,
            "error": self.error or (MAC_NO_CAPTURE if MAC and rtc.screen and not mac.can_capture() else None),
            "peers": sorted(({k: p[k] for k in ("id", "name", "ip", "port")} for p in peers),
                            key=lambda p: p["name"].lower()),
            "firewall": self.firewall,
            "requests": [{"rid": r["rid"], "name": r["name"], "ip": r["ip"], "kind": r.get("kind", "view"),
                          # the name is typed by whoever asks; the PC name comes from that address's own beacon
                          "pc": next((p["name"] for p in peers if p["ip"] == r["ip"]), None),
                          "left": max(0, round(ASK_SECONDS - (now - r["at"])))} for r in list(self.requests.values())],
            "viewers": [{"vid": v["vid"], "name": v["name"], "ip": v["ip"], "secs": round(now - v["since"]),
                         "marks": v.get("layer") is not None, "hidden": v.get("hidden", False),
                         "comments": v.get("comments", [])} for v in list(self.viewers.values())],
            "reviews": [{"fid": r["fid"], "name": r["name"], "ip": r["ip"], "comments": r["comments"],
                         "secs": round(now - r["at"]), "file": r["path"].name, "mine": r.get("mine", False)} for r in reversed(self.reviews)],
        }


def is_office_address(ip):
    try:
        a = ipaddress.ip_address(ip)
    except ValueError:
        return False
    a = getattr(a, "ipv4_mapped", None) or a
    return a.is_private or a.is_loopback or a.is_link_local


@web.middleware
async def guard(request, handler):
    """Every request: only from the office network, never sent by another website, and locked-down responses."""
    if not is_office_address(request.remote or ""):
        raise web.HTTPForbidden(text="office network only")
    origin = request.headers.get("Origin")
    # a web page on some other site can make the browser POST here; PixShare's own pages come from this address
    if request.method != "GET" and origin and origin != f"http://{request.host}":
        raise web.HTTPForbidden(text="wrong origin")
    resp = await handler(request)
    resp.headers.update({"X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer",
                         "Content-Security-Policy": "frame-ancestors 'none'", "X-Frame-Options": "DENY",
                         "Cache-Control": "no-store"})
    return resp


class Api:
    """What the main window's JavaScript can call (pywebview exposes public methods only)."""

    def __init__(self, backend):
        self._b = backend
        self._window = None
        self._updater = None

    def state(self):
        s = self._b.state()
        s.update(self._updater.state() if self._updater else {"version": "dev", "update": None})
        return s

    def install_update(self):
        import webview
        # closing every window ends webview.start(), so this copy exits and the new one takes over
        self._updater.install(lambda: [w.destroy() for w in list(webview.windows)])

    def answer(self, rid, allow):
        self._b.answer(rid, allow)

    def stop_viewer(self, vid):
        self._b.stop_viewer(vid)

    def rename(self, name):
        return self._b.rename(name)

    def _peer_url(self, peer_id):
        p = self._b.peers.get(peer_id)
        return p and f"http://{p['ip']}:{p['port']}/view"

    def view(self, peer_id):
        import webview

        url, p = self._peer_url(peer_id), self._b.peers.get(peer_id)
        if not url:
            return False
        if MAC:  # the browser is the Mac viewer that is known to work (WebRTC, http on the LAN)
            import webbrowser
            webbrowser.open(f"{url}?name={quote(self._b.name)}")
            return True
        webview.create_window(f"{p['name']} · PixShare", f"{url}?name={quote(self._b.name)}", width=1280, height=760,
                              min_size=(640, 400), background_color=window_bg())
        return True

    def copy_phone_link(self, peer_id):
        url = self._peer_url(peer_id)
        if url:
            copy(url)
        return url

    def hide_marks(self, vid, hidden):
        self._b.hide_marks(vid, hidden)

    def set_hidden(self, hidden):
        return self._b.set_hidden(hidden)

    def stop_control(self):
        self._b.stop_control()

    def fix_firewall(self):
        """Windows asks for admin once, then PixShare's firewall rules are set (and a Public network made Private)."""
        import firewall
        b = self._b
        ok = firewall.fix_elevated(sys.executable, b.port, private_network=bool(b.firewall and b.firewall["public"]))
        b.firewall = firewall.state(sys.executable)
        return ok

    def save_picture(self, vid):
        """Owner side: this screen + viewer vid's marks, saved like a sent picture. Returns the fid, or None."""
        v = self._b.viewers.get(vid)
        return v and self._b.make_review(v, mine=True)

    def _review(self, fid):
        r = next((r for r in self._b.reviews if r["fid"] == fid), None)
        return r if r and r["path"].exists() else None

    def review_image(self, fid):
        # Sent to the page as a data URL: the picture is never served on the network.
        r = self._review(fid)
        return r and "data:image/png;base64," + base64.b64encode(r["path"].read_bytes()).decode()

    def open_review(self, fid=None):
        r = self._review(fid)
        if MAC:
            subprocess.run(["open", "-R", str(r["path"])] if r else ["open", str(review_folder())], check=False)
        elif r:
            subprocess.run(["explorer", "/select,", str(r["path"])], check=False)
        else:
            os.startfile(review_folder())

    def save_review(self, fid):
        """Save as...: copy the picture wherever the user picks. Returns the new path, or None."""
        import shutil
        import webview
        r = self._review(fid)
        if not r or not self._window:
            return None
        picked = self._window.create_file_dialog(webview.FileDialog.SAVE, save_filename=r["path"].name,
                                                 file_types=("PNG picture (*.png)",))
        if not picked:
            return None
        target = picked if isinstance(picked, str) else picked[0]
        shutil.copyfile(r["path"], target)
        return target

    def copy_my_link(self):
        url = f"http://{rtc.lan_ip()}:{self._b.port}/view"
        copy(url)
        return url


def screen_size():
    # shortcut: assumes the captured monitor is the primary one (dxcam's default); fine for one-monitor desks.
    if MAC:
        return mac.screen_size()
    u = ctypes.windll.user32
    return u.GetSystemMetrics(0), u.GetSystemMetrics(1)


def review_folder():
    # The real Pictures folder (it may have moved to OneDrive), falling back to the home folder.
    path = Path.home() / "Pictures"
    try:
        buf = ctypes.c_wchar_p()
        guid = (ctypes.c_byte * 16)(*bytes.fromhex("30c1da33aeb5ba4f9e60c3f3b1ab2d06"))  # FOLDERID_Pictures
        if ctypes.windll.shell32.SHGetKnownFolderPath(ctypes.byref(guid), 0, None, ctypes.byref(buf)) == 0:
            path = Path(buf.value)
            ctypes.windll.ole32.CoTaskMemFree(buf)
    except (AttributeError, OSError):
        pass
    folder = path / "PixShare Reviews"
    folder.mkdir(parents=True, exist_ok=True)
    return folder


def save_review(frame, fmt, layer, path):
    """Full-resolution screen frame + the viewer's marks (premultiplied BGRA) -> lossless PNG."""
    from PIL import Image
    rgb = frame[..., 2::-1] if fmt == "bgra" else frame[..., :3]  # dxcam gives BGRA; the slow fallback gives RGB
    if layer is not None:
        h, w = rgb.shape[:2]
        if layer.shape[:2] != (h, w):  # the slow fallback captures every monitor: fit the marks onto it
            layer = np.asarray(Image.fromarray(layer).resize((w, h), Image.BILINEAR))
        marks, a = layer[..., 2::-1].astype(np.uint16), layer[..., 3:4].astype(np.uint16)
        rgb = (marks + rgb.astype(np.uint16) * (255 - a) // 255).astype(np.uint8)
    Image.fromarray(np.ascontiguousarray(rgb)).save(path, "PNG")


def marks_layer(png, size):
    """A viewer's see-through PNG -> premultiplied BGRA at screen size, or None when it is empty."""
    from PIL import Image
    im = Image.open(io.BytesIO(png))
    if im.width * im.height > 4096 * 4096:
        raise ValueError("too big")  # a tiny file can still claim a huge picture
    im = im.convert("RGBA")
    if im.size != size:
        im = im.resize(size, Image.BILINEAR)
    rgba = np.asarray(im)
    return premultiplied_bgra(rgba) if rgba[..., 3].any() else None


def control_banner(name, size, hotkey):
    """A red strip at the top of the owner's screen while someone controls it (the marks layer: never sent to viewers)."""
    from PIL import Image, ImageDraw, ImageFont
    w, h = size
    text = f"{name} is controlling your PC" + (f"  \u00b7  {hotkey} takes it back" if hotkey else "")
    try:
        font = ImageFont.truetype("segoeuib.ttf" if not MAC else "Helvetica", max(14, w // 110))
    except OSError:
        font = ImageFont.load_default(max(14, w // 110))
    im = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    l, t, r, b = d.textbbox((0, 0), text, font=font)
    pad = font.size
    box = ((w - (r - l)) // 2 - pad, 6, (w + (r - l)) // 2 + pad, 6 + (b - t) + pad)
    d.rounded_rectangle(box, radius=pad // 2, fill=(220, 38, 38, 235))
    d.text((box[0] + pad - l, box[1] + pad // 2 - t), text, font=font, fill=(255, 255, 255, 255))
    return premultiplied_bgra(np.asarray(im))


def composite(layers):
    """Stack several viewers' marks (premultiplied BGRA), later ones on top."""
    out = layers[0]
    for top in layers[1:]:
        out = (top + out.astype(np.uint16) * (255 - top[..., 3:4]) // 255).astype(np.uint8)
    return out


def premultiplied_bgra(rgba):
    """Browser PNGs have straight alpha; the marks layer is premultiplied BGRA."""
    a = rgba[..., 3:4].astype(np.uint16)
    bgr = (rgba[..., 2::-1].astype(np.uint16) * a // 255).astype(np.uint8)
    return np.ascontiguousarray(np.concatenate([bgr, rgba[..., 3:4]], axis=2))


def listen_hotkey(backend):
    """Ctrl+Alt+Shift+H hides/shows the screen (not Ctrl+Shift+H: Figma, Photoshop and VS Code use that), even when PixShare is minimized. Skipped if another app owns it."""
    from ctypes import wintypes
    u = ctypes.WinDLL("user32", use_last_error=True)
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_NOREPEAT, WM_HOTKEY = 0x1, 0x2, 0x4, 0x4000, 0x312
    if not u.RegisterHotKey(None, 1, MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, ord("H")):
        return
    backend.hotkey = "Ctrl+Alt+Shift+H"
    msg = wintypes.MSG()
    while u.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        if msg.message == WM_HOTKEY:
            backend.set_hidden(not rtc.hidden)
            u.MessageBeep(0x40 if rtc.hidden else 0)  # a sound, since the window may be out of sight


def mac_hotkey(backend):
    """Ctrl+Option+Shift+H on a Mac: registered on the main thread once the window is up."""
    from PyObjCTools import AppHelper

    def press():
        backend.set_hidden(not rtc.hidden)
        mac.beep()

    def register():
        try:
            if mac.register_hotkey(press):
                backend.hotkey = mac.HOTKEY_LABEL
        except Exception:
            pass
    AppHelper.callAfter(register)


def keep_out_of_capture(window):
    """Viewers and saved pictures never show PixShare's own window (Windows 10 2004+; older ones just show it)."""
    try:
        if MAC:
            mac.keep_out_of_capture(window.native)
            return
        from overlay import WDA_EXCLUDEFROMCAPTURE, user32
        user32.SetWindowDisplayAffinity(window.native.Handle.ToInt64(), WDA_EXCLUDEFROMCAPTURE)
    except Exception:
        pass


def window_bg():
    # Match the page's first paint to the Windows theme, so a light window doesn't flash dark on open.
    if MAC:
        dark = subprocess.run(["defaults", "read", "-g", "AppleInterfaceStyle"], capture_output=True, text=True).stdout
        return "#0f0e17" if "Dark" in dark else "#f3f2fa"
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize") as k:
            light = winreg.QueryValueEx(k, "AppsUseLightTheme")[0]
    except OSError:
        light = 1
    return "#f3f2fa" if light else "#0f0e17"


def copy(text):
    if MAC:
        subprocess.run(["pbcopy"], input=text.encode(), check=False)
        return
    # clip.exe: no extra dependency; CREATE_NO_WINDOW so no console flashes
    subprocess.run(["clip"], input=text.encode(), creationflags=0x08000000, check=False)


def bring_to_front(window):
    try:
        window.restore()
        window.show()
        window.on_top = True
        threading.Timer(1.5, lambda: setattr(window, "on_top", False)).start()
    except Exception:
        pass  # window closing
    if MAC:
        mac.beep()
    else:
        import winsound
        winsound.MessageBeep(winsound.MB_ICONASTERISK)


def main():
    import ctypes
    import webview

    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=APP_PORT)
    parser.add_argument("--name")
    parser.add_argument("--firewall", action="store_true", help="set the Windows Firewall rules (needs admin)")
    parser.add_argument("--private-network", action="store_true", help="with --firewall: make Public networks Private")
    parser.add_argument("--firewall-remove", action="store_true", help="remove the firewall rules (uninstall)")
    args = parser.parse_args()
    # anything this app starts (the elevated firewall step, an updated copy) is a new PixShare, not a part of this one
    os.environ["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
    if args.firewall or args.firewall_remove:
        import firewall
        sys.exit(firewall.remove(sys.executable) if args.firewall_remove
                 else firewall.apply(sys.executable, args.port, args.private_network))
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
    except Exception:
        pass
    if MAC:  # Python on a Mac doesn't use the system certificates: give the updater certifi's
        import certifi
        os.environ.setdefault("SSL_CERT_FILE", certifi.where())
    backend = Backend(args.port, args.name)
    backend.start()
    api = Api(backend)
    window = webview.create_window("PixShare", str(HERE / "pixshare_ui.html"), js_api=api, width=1060, height=700,
                                   min_size=(780, 520), background_color=window_bg())
    api._window = window
    api._updater = Updater()  # checks GitHub for a newer release (built exe only)
    backend.on_request = lambda: bring_to_front(window)
    if getattr(sys, "frozen", False) and not MAC:  # the installed app: are its firewall rules right?
        def check_firewall():
            import firewall
            backend.firewall = firewall.state(sys.executable)
        threading.Thread(target=check_firewall, daemon=True).start()
    window.events.shown += lambda: keep_out_of_capture(window)
    if MAC:
        window.events.shown += lambda: mac_hotkey(backend)
    else:
        threading.Thread(target=listen_hotkey, args=(backend,), daemon=True).start()
    # Not private: keeps the UI's saved choices (theme, viewer quality/fps) between runs.
    webview.start(private_mode=False, storage_path=str(SETTINGS.parent / "webview"))
    os._exit(0)  # window closed: end now, even if a capture/audio thread is still busy (frees the port for an update)


if __name__ == "__main__":
    main()
