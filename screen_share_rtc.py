"""Smooth screen share for the office network (view only), using WebRTC + H.264.

Run:  python screen_share_rtc.py [port]
Then give the printed link to the viewer; they open it in any browser (PC or phone, same network).
The older screen_share.py (MJPEG) stays as a backup if WebRTC is blocked somewhere.
"""
import asyncio
import ctypes
import fractions
import hmac
import queue
import secrets
import socket
import sys
import threading
import time
import warnings

import numpy as np
from aiohttp import web
from aiortc import (MediaStreamTrack, RTCConfiguration, RTCPeerConnection, RTCRtpSender, RTCSessionDescription,
                    VideoStreamTrack)
from aiortc.codecs import h264
from av import AudioFrame, VideoFrame
from PIL import ImageGrab

PORT = int(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1].isdigit() else 8766  # PixShare passes --flags
FPS = 30
MAX_W, MAX_H = 1920, 1080  # Full HD is enough to view artwork
TOKEN = secrets.token_urlsafe(8)  # new every start, so only people you send the link to can watch; None = refuse all
active = threading.Event()  # cleared = paused: nothing is captured or sent (the app's Stop button)

# shortcut: aiortc's H.264 limits are module constants (1 Mbps start, 3 Mbps max); raised for sharp 1080p artwork.
h264.DEFAULT_BITRATE = 4_000_000
h264.MAX_BITRATE = 20_000_000  # room for the 1440p / 4K choices; LAN can carry it

PAGE = """<!doctype html><title>Screen share</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>body{margin:0;background:#111;display:flex;justify-content:center;align-items:center;height:100vh;color:#aaa;font:16px sans-serif}
video{max-width:100%;max-height:100vh}
#snd{position:fixed;top:12px;right:12px;padding:10px 16px;font:16px sans-serif;border:0;border-radius:8px;background:#2d6cdf;color:#fff;cursor:pointer}</style>
<video id="v" autoplay playsinline muted></video><p id="s">Connecting...</p>
<button id="snd" hidden>&#128266; Sound on</button>
<script>
// Browsers only autoplay muted video, so sound starts after one click.
snd.onclick = () => { v.muted = false; v.play(); snd.remove(); };
(async () => {
  const pc = window.pc = new RTCPeerConnection({iceServers: []});  // window.pc: for checking stats in devtools
  pc.addTransceiver("video", {direction: "recvonly"});
  pc.addTransceiver("audio", {direction: "recvonly"});
  const stream = new MediaStream();  // one stream for both, so the audio track doesn't replace the video
  v.srcObject = stream;
  pc.ontrack = e => {
    stream.addTrack(e.track);
    if (e.track.kind === "video") s.remove(); else snd.hidden = false;
  };
  pc.onconnectionstatechange = () => { if (pc.connectionState === "failed") document.body.textContent = "Connection lost. Reload the page."; };
  await pc.setLocalDescription(await pc.createOffer());
  await new Promise(r => { if (pc.iceGatheringState === "complete") r(); else pc.onicegatheringstatechange = () => pc.iceGatheringState === "complete" && r(); });
  const res = await fetch("/offer?k=KEY", {method: "POST", body: JSON.stringify(pc.localDescription)});
  if (!res.ok) { document.body.textContent = "Wrong link."; return; }
  await pc.setRemoteDescription(await res.json());
})();
</script>"""


class Screen:
    """One capture thread for all viewers; viewers just read the newest frame."""

    def __init__(self):
        self.latest = None  # (pixels, pixel format), swapped in one step so viewers never see a mix
        self.fps = FPS  # capture rate: PixShare raises it to the fastest viewer's choice
        self.backend = "dxcam"
        self.cam = None
        if sys.platform == "darwin":  # mss: the main display at its normal (non-Retina) size, as BGRA
            self.backend = "mss"
            threading.Thread(target=self.loop, daemon=True).start()
            return
        try:
            import dxcam  # DXGI capture: fast, main monitor only

            # BGRA is DXGI's own format: no OpenCV needed, PyAV converts it during scaling.
            self.cam = dxcam.create(output_color="BGRA")
            if self.cam is None:
                raise RuntimeError("no DXGI output")
        except Exception as e:  # old PCs, Remote Desktop sessions
            print(f"Fast capture not available ({e}); using slower capture.")
            self.backend = "ImageGrab"
            self.cam = None
        threading.Thread(target=self.loop, daemon=True).start()

    def loop(self):
        # grab() runs in this thread (not dxcam's own), so a capture failure lands in our except, not a frozen stream.
        while True:
            if not active.is_set():
                self.latest = None  # never show an old picture after a restart
                active.wait()
            start = time.perf_counter()
            try:
                if self.backend == "mss":
                    if not hasattr(self, "sct"):
                        import mss
                        self.sct = mss.mss()  # made in this thread: mss isn't shared between threads
                    self.latest = (np.ascontiguousarray(np.asarray(self.sct.grab(self.sct.monitors[1]))), "bgra")
                elif self.cam:
                    frame = self.cam.grab()  # None when nothing changed on screen: keep the last frame
                    if frame is not None:
                        self.latest = (frame, "bgra")
                else:
                    self.latest = (np.asarray(ImageGrab.grab(all_screens=True).convert("RGB")), "rgb24")
            except Exception as e:  # DXGI loses access on UAC prompts, lock screen, display changes
                if self.backend == "mss":
                    print(f"Capture error ({e}); trying again.")
                    time.sleep(1)
                    continue
                print(f"Capture error ({e}); switching to slower capture.")
                self.cam, self.backend = None, "ImageGrab"
            time.sleep(max(0, 1 / self.fps - (time.perf_counter() - start)))


hidden = False  # the owner's "Hide my screen": viewers get a blur and silence, never the real picture or sound


def blur(frame):
    """Shrink to ~48 px wide and scale back up: shapes and colours only, no readable detail."""
    w, h = frame.width, frame.height
    tiny = frame.reformat(width=48, height=max(2, 48 * h // w // 2 * 2), format="yuv420p")
    return tiny.reformat(width=w, height=h, format="yuv420p", interpolation="BICUBIC")


def fit(w, h, max_w=MAX_W, max_h=MAX_H):
    scale = min(1, max_w / w, max_h / h)
    return int(w * scale) // 2 * 2, int(h * scale) // 2 * 2  # H.264 needs even sizes


class ScreenTrack(VideoStreamTrack):
    def __init__(self, screen):
        super().__init__()
        self.screen = screen
        self.fps, self.max_h = FPS, MAX_H  # each viewer can change these while watching
        self._t0 = self._pts = None

    async def recv(self):
        # Own pacing instead of next_timestamp(), which is fixed at 30 fps.
        if self._t0 is None:
            self._t0, self._pts = time.time(), 0
        else:
            self._pts += int(90000 / self.fps)
            await asyncio.sleep(max(0, self._t0 + self._pts / 90000 - time.time()))
        while self.screen.latest is None:
            await asyncio.sleep(0.05)
        img, fmt = self.screen.latest
        w, h = fit(img.shape[1], img.shape[0], self.max_h * 16 // 9, self.max_h)
        frame = VideoFrame.from_ndarray(img, format=fmt).reformat(width=w, height=h, format="yuv420p")
        if hidden:
            frame = blur(frame)
        frame.pts, frame.time_base = self._pts, fractions.Fraction(1, 90000)
        return frame


class Sound:
    """Captures what the PC's speakers play (not the microphone) and copies it to every viewer."""

    RATE, CHUNK = 48000, 960  # 20 ms chunks, the size Opus sends

    def __init__(self):
        self.listeners = set()
        self.lock = threading.Lock()
        self.name = None
        try:
            import soundcard as sc

            # Windows skips audio at start-up and on pauses; soundcard warns each time, which is just noise here.
            warnings.filterwarnings("ignore", message="data discontinuity")
            speaker = sc.default_speaker()
            self.mic = sc.get_microphone(id=str(speaker.name), include_loopback=True)
            self.name = speaker.name
        except Exception as e:
            print(f"Sound not available ({e}); sharing picture only.")
            return
        threading.Thread(target=self.loop, daemon=True).start()

    def loop(self):
        try:
            ctypes.windll.ole32.CoInitializeEx(None, 0)  # Windows audio needs COM in every thread that uses it
            with self.mic.recorder(samplerate=self.RATE, channels=2, blocksize=self.CHUNK) as rec:
                while True:
                    data = rec.record(numframes=self.CHUNK)  # float32 (960, 2); silence arrives as zeros
                    if not active.is_set():
                        continue  # keep reading so Windows' buffer doesn't fill, but send nothing
                    pcm = (np.clip(data, -1, 1) * 32767).astype(np.int16).reshape(1, -1)  # interleaved L R L R
                    with self.lock:
                        for q in self.listeners:
                            if q.full():  # this viewer is behind: drop the oldest chunk to keep the delay low
                                try:
                                    q.get_nowait()
                                except queue.Empty:
                                    pass
                            q.put_nowait(pcm)
        except Exception as e:
            print(f"Sound capture stopped ({e}); picture continues.")


class SoundTrack(MediaStreamTrack):
    kind = "audio"

    def __init__(self, sound):
        super().__init__()
        self.sound = sound
        self.q = queue.Queue(maxsize=10)  # at most 200 ms of delay
        self.pts = 0
        with sound.lock:
            sound.listeners.add(self.q)

    async def recv(self):
        try:
            pcm = await asyncio.to_thread(self.q.get, timeout=0.1)
        except queue.Empty:  # capture stopped: send silence so the call stays up
            pcm = np.zeros((1, Sound.CHUNK * 2), np.int16)
        if hidden:
            pcm = np.zeros((1, Sound.CHUNK * 2), np.int16)
        frame = AudioFrame.from_ndarray(pcm, format="s16", layout="stereo")
        frame.sample_rate = Sound.RATE
        frame.pts, frame.time_base = self.pts, fractions.Fraction(1, Sound.RATE)
        self.pts += Sound.CHUNK
        return frame

    def stop(self):
        super().stop()
        with self.sound.lock:
            self.sound.listeners.discard(self.q)


screen = None
sound = None
pcs = set()


def authorized(request):
    token = TOKEN
    return token is not None and hmac.compare_digest(request.query.get("k", ""), token)


async def index(request):
    if not authorized(request):
        raise web.HTTPForbidden(text="Wrong or missing link key")
    return web.Response(text=PAGE.replace("KEY", TOKEN), content_type="text/html")


async def offer(request):
    if not authorized(request):
        raise web.HTTPForbidden(text="Wrong or missing link key")
    params = await request.json()
    pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))  # LAN only: no outside STUN servers
    pcs.add(pc)

    @pc.on("connectionstatechange")
    async def on_state():
        print(f"{request.remote} {pc.connectionState}")
        if pc.connectionState in ("failed", "closed"):
            for s in pc.getSenders():
                if s.track:
                    s.track.stop()  # unsubscribes this viewer from the sound
            await pc.close()
            pcs.discard(pc)

    if sound.name:
        pc.addTrack(SoundTrack(sound))
    sender = pc.addTrack(ScreenTrack(screen))
    # Force H.264: browsers decode it in hardware, and aiortc's VP8 encoder is too slow for 1080p.
    h264_codecs = [c for c in RTCRtpSender.getCapabilities("video").codecs if c.mimeType == "video/H264"]
    next(t for t in pc.getTransceivers() if t.sender == sender).setCodecPreferences(h264_codecs)
    await pc.setRemoteDescription(RTCSessionDescription(sdp=params["sdp"], type=params["type"]))
    await pc.setLocalDescription(await pc.createAnswer())
    return web.json_response({"sdp": pc.localDescription.sdp, "type": pc.localDescription.type})


async def close_all(app=None):
    await asyncio.gather(*(pc.close() for pc in list(pcs)))


def make_app():
    app = web.Application()
    app.router.add_get("/", index)
    app.router.add_post("/offer", offer)
    app.on_shutdown.append(close_all)
    return app


loop = None  # the server's event loop, when run in the background by the desktop app


def serve_in_background(port=PORT):
    """For the desktop app: run the web server in this (background) thread. Raises OSError if the port is taken."""
    global loop
    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    runner = web.AppRunner(make_app())
    loop.run_until_complete(runner.setup())
    loop.run_until_complete(web.TCPSite(runner, "0.0.0.0", port).start())
    loop.run_forever()


def disconnect_all():
    """Called from another thread: drop every viewer now."""
    if loop:
        asyncio.run_coroutine_threadsafe(close_all(), loop)


def watching():
    return sum(pc.connectionState == "connected" for pc in list(pcs))


def lan_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("10.255.255.255", 1))  # no packet is sent; just picks the LAN interface
        return s.getsockname()[0]
    except OSError:
        return "127.0.0.1"
    finally:
        s.close()


if __name__ == "__main__":
    active.set()
    screen = Screen()
    sound = Sound()
    app = make_app()
    print(f"Capture: {screen.backend} | Sound: {sound.name or 'off'}", flush=True)
    print(f"Sharing screen. Send this link to the viewer:\n  http://{lan_ip()}:{PORT}/?k={TOKEN}", flush=True)
    print("Close this window to stop sharing.", flush=True)
    web.run_app(app, host="0.0.0.0", port=PORT, print=None)
