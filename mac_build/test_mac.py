"""Checks the Mac pieces on a real macOS (GitHub's Mac runners). Run from the repo folder: python mac_build/test_mac.py

Hard failures exit 1. Screen-capture checks need Screen Recording permission; when the runner doesn't have it,
they are reported as "not checked here" (and must be tried on a real Mac).
"""
import json
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import numpy as np  # noqa: E402

failed = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""), flush=True)
    if not ok:
        failed.append(name)


def info(text):
    print("INFO " + text, flush=True)


# ---- 1. libraries
import av  # noqa: E402
check("H.264 encoder in PyAV", av.codec.Codec("libx264", "w") is not None)
import mac  # noqa: E402
import pixshare  # noqa: E402
import screen_share_rtc as rtc  # noqa: E402
check("pixshare imports on macOS", pixshare.MAC)
w, h = pixshare.screen_size()
check("screen size", w > 0 and h > 0, f"{w}x{h}")

# ---- 2. backend: status, hidden screen, owner picture (same as the Windows test)
b = pixshare.Backend(47813, "MacTest")
b.start()
check("backend started", not b.error, b.error or "")


def req(path, method="GET"):
    r = urllib.request.Request(f"http://127.0.0.1:47813{path}", method=method)
    try:
        with urllib.request.urlopen(r, timeout=20) as x:
            return x.status, x.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()


check("/view page", req("/view")[0] == 200)
check("/status refuses strangers", req("/status?vid=nope")[0] == 403)
rtc.screen = rtc.Screen()
rtc.active.set()
for _ in range(100):
    if rtc.screen.latest is not None:
        break
    time.sleep(0.1)
check("mss capture gives frames", rtc.screen.latest is not None, rtc.screen.backend)
if rtc.screen.latest is not None:
    f = rtc.screen.latest[0]
    info(f"frame {f.shape[1]}x{f.shape[0]}, screen {w}x{h}")
b.viewers["v1"] = {"vid": "v1", "name": "Nimal", "ip": "1.2.3.4", "since": time.time(), "comments": [{"n": 1, "text": "Bigger"}]}
b.set_hidden(True)
check("/status says hidden", json.loads(req("/status?vid=v1")[1])["hidden"] is True)
check("Send picture refused while hidden", req("/snapshot?vid=v1", "POST")[0] == 409)
b.set_hidden(False)
fid = pixshare.Api(b).save_picture("v1")
check("owner Save picture", bool(fid))
if fid:
    r = b.reviews[-1]
    check("picture saved in Pictures/PixShare Reviews", r["path"].exists() and "PixShare Reviews" in str(r["path"]))
    for p in (r["path"], r["path"].with_suffix(".txt")):
        p.unlink(missing_ok=True)
check("Application Support settings path", "Library/Application Support/PixShare" in str(pixshare.SETTINGS))

# ---- 3. AppKit on the main thread: overlay, capture exclusion, hot key
import AppKit  # noqa: E402
import mss  # noqa: E402
from PyObjCTools import AppHelper  # noqa: E402

app = AppKit.NSApplication.sharedApplication()
app.setActivationPolicy_(AppKit.NSApplicationActivationPolicyAccessory)


def has_color(rgb, box):
    """Does the main display show this colour (within 12 levels) in most of the box (x, y, w, h in points)?"""
    with mss.mss() as s:
        mon = s.monitors[1]
        img = np.asarray(s.grab({"left": mon["left"] + box[0], "top": mon["top"] + box[1], "width": box[2], "height": box[3]}))
    px = img[..., 2::-1].reshape(-1, 3).astype(int)
    return (np.abs(px - rgb).max(axis=1) < 12).mean() > 0.5


def main_thread_tests():
    try:
        # control: a normal window in pure green must show up in a capture
        frame = AppKit.NSScreen.screens()[0].frame()
        rect = ((100, frame.size.height - 400), (300, 300))  # Cocoa counts y from the bottom
        ctl = AppKit.NSWindow.alloc().initWithContentRect_styleMask_backing_defer_(
            rect, AppKit.NSWindowStyleMaskBorderless, AppKit.NSBackingStoreBuffered, False)
        ctl.setBackgroundColor_(AppKit.NSColor.colorWithSRGBRed_green_blue_alpha_(0, 1, 0, 1))
        ctl.setLevel_(AppKit.NSScreenSaverWindowLevel)
        ctl.orderFrontRegardless()
        AppHelper.callLater(1.5, step2, ctl)
    except Exception as e:
        check("main-thread tests", False, repr(e))
        AppHelper.stopEventLoop()


def step2(ctl):
    try:
        capture_ok = has_color((0, 255, 0), (150, 150, 200, 200))
        ctl.orderOut_(None)
        if not capture_ok:
            info("capture of other windows not allowed on this runner: overlay exclusion NOT CHECKED here (try on a real Mac)")
        # overlay in pure red over the same spot; with sharingType none it must NOT be in the capture
        ov = mac.Overlay(w, h)
        layer = np.zeros((h, w, 4), np.uint8)
        layer[100:400, 100:400] = (0, 0, 255, 255)  # premultiplied BGRA red
        ov.show(layer)
        AppHelper.callLater(1.5, step3, ov, capture_ok)
    except Exception as e:
        check("overlay", False, repr(e))
        AppHelper.stopEventLoop()


def step3(ov, capture_ok):
    try:
        check("overlay window shown", bool(ov.win and ov.win.isVisible()))
        if capture_ok:
            check("overlay kept out of screen capture", not has_color((255, 0, 0), (150, 150, 200, 200)))
        ov.show(None)
        check("Ctrl+Option+Shift+H registered", mac.register_hotkey(lambda: None))
        check("Screen Recording check runs", mac.can_capture() in (True, False))
    except Exception as e:
        check("overlay/hot key", False, repr(e))
    AppHelper.stopEventLoop()


AppHelper.callAfter(main_thread_tests)
threading.Timer(60, lambda: AppHelper.callAfter(AppHelper.stopEventLoop)).start()  # never hang the build
AppHelper.runEventLoop(installInterrupt=True)

print(f"\n{len(failed)} failed: {failed}" if failed else "\nall checks passed")
sys.exit(1 if failed else 0)
