"""End-to-end check of a running PixShare (Rust or Python): a real WebRTC viewer asks to view and counts pictures.

Usage: python e2e_view.py http://127.0.0.1:47813 [--min-fps 20] [--size 1920x1080]
The PixShare under test must be started with --auto-allow (test builds only), or someone must click Allow.
"""

import argparse
import asyncio
import sys
import time

import aiohttp
import aioice.ice
from aiortc import RTCConfiguration, RTCPeerConnection, RTCSessionDescription


async def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("base")
    ap.add_argument("--min-fps", type=float, default=20)
    ap.add_argument("--size", default="1920x1080")
    ap.add_argument("--seconds", type=float, default=6)
    ap.add_argument("--tone", action=argparse.BooleanOptionalAction, default=True, help="the app plays its test tone (--test-pattern)")
    a = ap.parse_args()
    want_w, want_h = (int(v) for v in a.size.split("x"))
    if "127.0.0.1" in a.base:
        # local runs keep PixShare on loopback (no firewall prompt); aiortc skips loopback unless told
        aioice.ice.get_host_addresses = lambda use_ipv4, use_ipv6: ["127.0.0.1"]
    failures = []

    def check(ok, what):
        print(("ok    " if ok else "FAIL  ") + what)
        if not ok:
            failures.append(what)

    async with aiohttp.ClientSession() as http:
        async with http.get(f"{a.base}/view") as r:
            page = await r.text()
            check(r.status == 200 and "<video" in page and '/*OWNER*/""' not in page, "viewer page is served with the owner's name")

        async with http.get(f"{a.base}/status?vid=nobody") as r:
            check(r.status == 403, f"status of a stranger is refused ({r.status})")

        pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))  # office network only, like PixShare
        pc.addTransceiver("video", direction="recvonly")
        pc.addTransceiver("audio", direction="recvonly")  # the browser viewer asks for sound too
        pc.createDataChannel("control")  # and opens the control channel before the offer
        got = asyncio.get_event_loop().create_future()
        frames = []
        sound = []  # (time, loudest sample) per piece of sound

        @pc.on("track")
        def on_track(track):
            if track.kind == "audio":
                async def listen():
                    while True:
                        try:
                            f = await track.recv()
                        except Exception:
                            return
                        sound.append((time.perf_counter(), int(abs(f.to_ndarray()).max())))
                asyncio.ensure_future(listen())
                return
            if track.kind != "video":
                return

            async def pull():
                while True:
                    try:
                        f = await track.recv()
                    except Exception:
                        return
                    frames.append((time.perf_counter(), f.width, f.height))
                    if not got.done():
                        got.set_result(True)

            asyncio.ensure_future(pull())

        await pc.setLocalDescription(await pc.createOffer())
        body = {"sdp": pc.localDescription.sdp, "type": "offer", "name": "E2E viewer"}
        async with http.post(f"{a.base}/offer", json=body) as r:
            check(r.status == 200, f"offer accepted ({r.status})")
            if r.status != 200:
                print(await r.text())
                return 1
            ans = await r.json()
        check(len(ans.get("vid", "")) >= 16, "answer carries a viewer id")
        await pc.setRemoteDescription(RTCSessionDescription(ans["sdp"], ans["type"]))

        try:
            await asyncio.wait_for(got, 15)
            check(True, "first picture arrived")
        except asyncio.TimeoutError:
            check(False, "first picture arrived within 15 s")
        else:
            start = time.perf_counter()
            await asyncio.sleep(a.seconds)
            recent = [f for f in frames if f[0] >= start]
            fps = len(recent) / a.seconds
            check(fps >= a.min_fps, f"frame rate {fps:.1f} fps (need {a.min_fps})")
            w, h = frames[-1][1], frames[-1][2]
            check((w, h) == (want_w, want_h), f"picture size {w}x{h} (want {want_w}x{want_h})")
            heard = [v for t, v in sound if t >= start]
            check(len(heard) >= a.seconds * 30, f"sound arrives ({len(heard) / a.seconds:.0f} pieces/s, want 50)")
            if a.tone:
                check(max(heard, default=0) > 3000, f"the test tone is heard (loudest {max(heard, default=0)})")

            async with http.get(f"{a.base}/status?vid={ans['vid']}") as r:
                check(r.status == 200 and (await r.json()).get("control") == "off", "status works for the viewer")
            async with http.post(f"{a.base}/bye?vid={ans['vid']}") as r:
                check(r.status == 200, "bye")
            async with http.get(f"{a.base}/status?vid={ans['vid']}") as r:
                check(r.status == 403, "after bye the viewer is gone")
        await pc.close()

    print("\nALL PASSED" if not failures else f"\n{len(failures)} FAILED")
    return 1 if failures else 0


if __name__ == "__main__":
    # Windows' default event loop can wait forever for a UDP socket to close when a packet arrives at that moment
    # (aiortc closes its spare sockets just as PixShare's first packets come in); the selector loop doesn't.
    loop = asyncio.SelectorEventLoop if sys.platform == "win32" else None
    with asyncio.Runner(loop_factory=loop) as runner:
        sys.exit(runner.run(asyncio.wait_for(main(), 120)))
