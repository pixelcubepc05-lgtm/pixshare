"""Share this PC's screen with others on the office network (view only).

Run:  python screen_share.py [port]
Then give the printed link to the other person; they open it in any browser.
"""
import hmac
import io
import secrets
import socket
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

from PIL import Image, ImageGrab

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
FPS = 30  # upper limit; a 2560x1440 grab takes ~50 ms, so real speed is ~15-20 fps
QUALITY = 60
MAX_SIZE = (1920, 1080)  # Full HD is enough to view, and needs much less WiFi
TOKEN = secrets.token_urlsafe(8)  # new every start, so only people you send the link to can watch

PAGE = b"""<!doctype html><title>Screen share</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>body{margin:0;background:#111;display:flex;justify-content:center;align-items:center;height:100vh}
img{max-width:100%;max-height:100vh}</style>
<img src="/stream?k=KEY" alt="Shared screen">"""


latest = None  # newest JPEG, shared by all viewers so extra viewers cost no extra capture
new_frame = threading.Condition()


def capture_loop():
    global latest
    while True:
        start = time.perf_counter()
        img = ImageGrab.grab(all_screens=True)
        if img.mode != "RGB":  # convert() always copies (~10 ms), so only when JPEG needs it
            img = img.convert("RGB")
        img.thumbnail(MAX_SIZE, Image.BOX)  # keeps aspect ratio; BOX is the fastest good-looking downscale
        buf = io.BytesIO()
        img.save(buf, "JPEG", quality=QUALITY)
        with new_frame:
            latest = buf.getvalue()
            new_frame.notify_all()
        time.sleep(max(0, 1 / FPS - (time.perf_counter() - start)))  # only wait the time left in this frame


def frame():
    with new_frame:
        new_frame.wait(timeout=2)
        return latest


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlparse(self.path)
        key = parse_qs(url.query).get("k", [""])[0]
        if not hmac.compare_digest(key, TOKEN):
            self.send_error(403, "Wrong or missing link key")
            return
        if url.path == "/":
            body = PAGE.replace(b"KEY", TOKEN.encode())
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif url.path == "/stream":
            self.send_response(200)
            self.send_header("Content-Type", "multipart/x-mixed-replace; boundary=frame")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while True:
                    jpg = frame()
                    if jpg is None:
                        continue
                    self.wfile.write(b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: %d\r\n\r\n" % len(jpg))
                    self.wfile.write(jpg + b"\r\n")
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                pass  # viewer closed the tab
        else:
            self.send_error(404)

    def log_message(self, fmt, *args):
        print(f"{self.client_address[0]} {fmt % args}")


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
    threading.Thread(target=capture_loop, daemon=True).start()
    server = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
    print(f"Sharing screen. Send this link to the viewer:\n  http://{lan_ip()}:{PORT}/?k={TOKEN}", flush=True)
    print("Press Ctrl+C to stop sharing.", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("Stopped.")
