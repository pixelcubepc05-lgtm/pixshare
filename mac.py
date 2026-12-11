"""macOS pieces of PixShare: the marks layer, the hide shortcut, and keeping windows out of screen capture.

Everything that touches AppKit runs on the main thread (pywebview's Cocoa run loop), via AppHelper.callAfter.
"""
import ctypes
import io

import numpy as np

HOTKEY_LABEL = "⌃⌥⇧H"  # Ctrl+Option+Shift+H (Cmd shortcuts are taken by design apps)
NSWindowSharingNone = 0  # left out of screenshots and screen capture


def screen_size():
    """The main display in points: the size mss captures (nominal resolution) and the marks layer covers."""
    import mss
    with mss.mss() as s:
        m = s.monitors[1]
        return m["width"], m["height"]


def can_capture():
    """True when macOS lets PixShare see other apps' windows (Screen Recording). Asks once if not."""
    try:
        import Quartz
        if Quartz.CGPreflightScreenCaptureAccess():
            return True
        Quartz.CGRequestScreenCaptureAccess()  # shows the system prompt the first time only
        return False
    except Exception:
        return True  # very old macOS: no such check, capture just works


def keep_out_of_capture(nswindow):
    from PyObjCTools import AppHelper
    AppHelper.callAfter(nswindow.setSharingType_, NSWindowSharingNone)


def beep():
    try:
        import AppKit
        AppKit.NSBeep()
    except Exception:
        pass


def _png(bgra):
    """Premultiplied BGRA -> straight-alpha RGBA PNG bytes (what NSImage reads)."""
    from PIL import Image
    a = bgra[..., 3:4].astype(np.uint16)
    rgb = np.where(a > 0, bgra[..., 2::-1].astype(np.uint16) * 255 // np.maximum(a, 1), 0).astype(np.uint8)
    out = io.BytesIO()
    Image.fromarray(np.concatenate([rgb, bgra[..., 3:4]], axis=2), "RGBA").save(out, "PNG", compress_level=1)
    return out.getvalue()


class Overlay:
    """A see-through, click-through window over the main display showing viewers' marks."""

    def __init__(self, width, height):
        self.size = (width, height)
        self.excluded = True  # sharingType none keeps it out of the capture, so marks aren't shown twice
        self.win = self.view = None

    def show(self, bgra):
        """Show a premultiplied BGRA image, or None to hide. Safe from any thread."""
        from PyObjCTools import AppHelper
        AppHelper.callAfter(self._apply, None if bgra is None else _png(bgra))

    def _make(self):
        import AppKit
        frame = AppKit.NSScreen.screens()[0].frame()  # the display with the menu bar: the one mss captures
        win = AppKit.NSWindow.alloc().initWithContentRect_styleMask_backing_defer_(
            frame, AppKit.NSWindowStyleMaskBorderless, AppKit.NSBackingStoreBuffered, False)
        win.setOpaque_(False)
        win.setBackgroundColor_(AppKit.NSColor.clearColor())
        win.setHasShadow_(False)
        win.setIgnoresMouseEvents_(True)
        win.setLevel_(AppKit.NSScreenSaverWindowLevel)
        win.setCollectionBehavior_(AppKit.NSWindowCollectionBehaviorCanJoinAllSpaces
                                   | AppKit.NSWindowCollectionBehaviorStationary
                                   | AppKit.NSWindowCollectionBehaviorIgnoresCycle)
        win.setSharingType_(NSWindowSharingNone)
        win.setReleasedWhenClosed_(False)
        view = AppKit.NSImageView.alloc().initWithFrame_(((0, 0), (frame.size.width, frame.size.height)))
        view.setImageScaling_(AppKit.NSImageScaleAxesIndependently)  # marks are drawn at this display's size
        win.setContentView_(view)
        self.win, self.view = win, view

    def _apply(self, png):
        import AppKit
        if self.win is None:
            self._make()
        if png is None:
            self.win.orderOut_(None)
            return
        self.view.setImage_(AppKit.NSImage.alloc().initWithData_(AppKit.NSData.dataWithBytes_length_(png, len(png))))
        self.win.orderFrontRegardless()


# ---------- Ctrl+Option+Shift+H (Carbon hot keys need no Accessibility permission) ----------
class _EventTypeSpec(ctypes.Structure):
    _fields_ = [("eventClass", ctypes.c_uint32), ("eventKind", ctypes.c_uint32)]


class _EventHotKeyID(ctypes.Structure):
    _fields_ = [("signature", ctypes.c_uint32), ("id", ctypes.c_uint32)]


_HANDLER = ctypes.CFUNCTYPE(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p)
_keep = []  # the callback and hot key ref must outlive this module's functions


def _fourcc(s):
    return int.from_bytes(s.encode(), "big")


def register_hotkey(on_press):
    """Call on the main thread. Returns True when the shortcut is PixShare's."""
    carbon = ctypes.CDLL("/System/Library/Frameworks/Carbon.framework/Carbon")
    carbon.GetApplicationEventTarget.restype = ctypes.c_void_p
    carbon.InstallEventHandler.argtypes = [ctypes.c_void_p, _HANDLER, ctypes.c_uint32, ctypes.POINTER(_EventTypeSpec),
                                           ctypes.c_void_p, ctypes.c_void_p]
    carbon.InstallEventHandler.restype = ctypes.c_int32
    carbon.RegisterEventHotKey.argtypes = [ctypes.c_uint32, ctypes.c_uint32, _EventHotKeyID, ctypes.c_void_p, ctypes.c_uint32,
                                           ctypes.POINTER(ctypes.c_void_p)]
    carbon.RegisterEventHotKey.restype = ctypes.c_int32

    def handler(_call, _event, _data):
        try:
            on_press()
        except Exception:
            pass
        return 0

    cb = _HANDLER(handler)
    target = carbon.GetApplicationEventTarget()
    spec = _EventTypeSpec(_fourcc("keyb"), 5)  # kEventClassKeyboard, kEventHotKeyPressed
    if carbon.InstallEventHandler(target, cb, 1, ctypes.byref(spec), None, None) != 0:
        return False
    ref = ctypes.c_void_p()
    control, option, shift, key_h = 0x1000, 0x0800, 0x0200, 0x04  # controlKey, optionKey, shiftKey, kVK_ANSI_H
    ok = carbon.RegisterEventHotKey(key_h, control | option | shift, _EventHotKeyID(_fourcc("PxSh"), 1), target, 0,
                                    ctypes.byref(ref)) == 0
    _keep.extend([cb, ref])
    return ok
