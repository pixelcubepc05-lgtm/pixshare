"""Remote control (Windows): a viewer's mouse and key messages become real input on this PC, via SendInput.

Messages arrive as short JSON from the viewer's browser and are untrusted: everything is checked and clamped.
  {"t": "m", "x": 0..1, "y": 0..1}                    move (fractions of the shared screen)
  {"t": "b", "b": 0|1|2, "d": true|false, "x", "y"}   button left/middle/right down or up, at x, y
  {"t": "w", "d": -1200..1200}                        wheel, in Windows units (120 = one notch, + = away from you)
  {"t": "k", "c": "KeyA", "d": true|false}            key down/up by its physical position (KeyboardEvent.code)
"""
import ctypes
import json
import math
import sys

available = sys.platform == "win32"
MAX_MESSAGE = 200

MOVE, ABSOLUTE, WHEEL = 0x0001, 0x8000, 0x0800
BUTTONS = {0: (0x0002, 0x0004), 1: (0x0020, 0x0040), 2: (0x0008, 0x0010)}  # left, middle, right: (down, up)
KEY_EXTENDED, KEY_UP, KEY_SCANCODE = 0x0001, 0x0002, 0x0008

# KeyboardEvent.code -> keyboard scan code; codes above 0xFF are "extended" keys (0xE0 prefix)
SCAN = {"Escape": 0x01, "Minus": 0x0C, "Equal": 0x0D, "Backspace": 0x0E, "Tab": 0x0F, "BracketLeft": 0x1A,
        "BracketRight": 0x1B, "Enter": 0x1C, "ControlLeft": 0x1D, "Semicolon": 0x27, "Quote": 0x28, "Backquote": 0x29,
        "ShiftLeft": 0x2A, "Backslash": 0x2B, "Comma": 0x33, "Period": 0x34, "Slash": 0x35, "ShiftRight": 0x36,
        "NumpadMultiply": 0x37, "AltLeft": 0x38, "Space": 0x39, "CapsLock": 0x3A, "NumLock": 0x45, "ScrollLock": 0x46,
        "Numpad7": 0x47, "Numpad8": 0x48, "Numpad9": 0x49, "NumpadSubtract": 0x4A, "Numpad4": 0x4B, "Numpad5": 0x4C,
        "Numpad6": 0x4D, "NumpadAdd": 0x4E, "Numpad1": 0x4F, "Numpad2": 0x50, "Numpad3": 0x51, "Numpad0": 0x52,
        "NumpadDecimal": 0x53, "IntlBackslash": 0x56, "F11": 0x57, "F12": 0x58,
        "ControlRight": 0x11D, "AltRight": 0x138, "NumpadEnter": 0x11C, "NumpadDivide": 0x135, "Insert": 0x152,
        "Delete": 0x153, "Home": 0x147, "End": 0x14F, "PageUp": 0x149, "PageDown": 0x151, "ArrowUp": 0x148,
        "ArrowLeft": 0x14B, "ArrowDown": 0x150, "ArrowRight": 0x14D, "MetaLeft": 0x15B, "MetaRight": 0x15C,
        "ContextMenu": 0x15D}
SCAN.update({f"Key{c}": s for c, s in zip("QWERTYUIOP", range(0x10, 0x1A))})
SCAN.update({f"Key{c}": s for c, s in zip("ASDFGHJKL", range(0x1E, 0x27))})
SCAN.update({f"Key{c}": s for c, s in zip("ZXCVBNM", range(0x2C, 0x33))})
SCAN.update({f"Digit{d}": 0x02 + i for i, d in enumerate("1234567890")})
SCAN.update({f"F{n}": 0x3A + n for n in range(1, 11)})


class _MOUSE(ctypes.Structure):
    _fields_ = [("dx", ctypes.c_long), ("dy", ctypes.c_long), ("mouseData", ctypes.c_uint32),
                ("dwFlags", ctypes.c_uint32), ("time", ctypes.c_uint32), ("dwExtraInfo", ctypes.c_size_t)]


class _KEY(ctypes.Structure):
    _fields_ = [("wVk", ctypes.c_uint16), ("wScan", ctypes.c_uint16), ("dwFlags", ctypes.c_uint32),
                ("time", ctypes.c_uint32), ("dwExtraInfo", ctypes.c_size_t)]


class _U(ctypes.Union):
    _fields_ = [("mi", _MOUSE), ("ki", _KEY)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", ctypes.c_uint32), ("u", _U)]


def mouse(flags, x=0, y=0, data=0):
    return INPUT(0, _U(mi=_MOUSE(x, y, data & 0xFFFFFFFF, flags, 0, 0)))


def key(scan, up):
    flags = KEY_SCANCODE | (KEY_EXTENDED if scan > 0xFF else 0) | (KEY_UP if up else 0)
    return INPUT(1, _U(ki=_KEY(0, scan & 0xFF, flags, 0, 0)))


def send(*inputs):
    """The only place input really happens (tests replace this)."""
    arr = (INPUT * len(inputs))(*inputs)
    ctypes.windll.user32.SendInput(len(inputs), arr, ctypes.sizeof(INPUT))


def _frac(v):
    v = float(v)
    if not math.isfinite(v):
        raise ValueError
    return min(1.0, max(0.0, v))


def _at(m):
    # without VIRTUALDESK, 0..65535 spans the primary monitor: the one PixShare shares
    return mouse(MOVE | ABSOLUTE, round(_frac(m["x"]) * 65535), round(_frac(m["y"]) * 65535))


class Injector:
    """Plays one controller's messages. Remembers what it pressed so release_all() never leaves a key held down."""

    def __init__(self):
        self.keys, self.buttons = set(), set()

    def handle(self, raw):
        if not isinstance(raw, str) or len(raw) > MAX_MESSAGE:
            return
        try:
            m = json.loads(raw)
            t = m["t"]
            if t == "m":
                send(_at(m))
            elif t == "b":
                b, down = int(m["b"]), bool(m["d"])
                if b not in BUTTONS or (not down and b not in self.buttons):
                    return
                send(_at(m), mouse(BUTTONS[b][0 if down else 1]))
                (self.buttons.add if down else self.buttons.discard)(b)
            elif t == "w":
                d = max(-1200, min(1200, int(m["d"])))
                if d:
                    send(mouse(WHEEL, data=d))
            elif t == "k":
                scan, down = SCAN.get(str(m["c"])), bool(m["d"])
                if scan is None or (not down and scan not in self.keys):
                    return
                send(key(scan, not down))
                (self.keys.add if down else self.keys.discard)(scan)
        except (ValueError, KeyError, TypeError, OverflowError):
            return  # garbled or hostile: ignore

    def release_all(self):
        ups = [key(s, True) for s in self.keys] + [mouse(BUTTONS[b][1]) for b in self.buttons]
        self.keys.clear()
        self.buttons.clear()
        if ups:
            send(*ups)


if __name__ == "__main__":  # self-check without touching the real mouse or keyboard
    sent = []
    send = lambda *i: sent.extend(i)  # noqa: E731
    assert ctypes.sizeof(INPUT) == (40 if ctypes.sizeof(ctypes.c_void_p) == 8 else 28)
    inj = Injector()
    inj.handle('{"t":"m","x":0.5,"y":2}')
    assert (sent[-1].u.mi.dx, sent[-1].u.mi.dy) == (32768, 65535)  # clamped to the screen
    inj.handle('{"t":"k","c":"ArrowUp","d":true}')
    assert sent[-1].u.ki.wScan == 0x48 and sent[-1].u.ki.dwFlags == KEY_SCANCODE | KEY_EXTENDED
    inj.handle('{"t":"k","c":"ControlLeft","d":true}')
    inj.handle('{"t":"b","b":0,"d":true,"x":0.1,"y":0.1}')
    n = len(sent)
    for bad in ['{"t":"k","c":"Launch","d":true}', '{"t":"b","b":7,"d":true,"x":0,"y":0}', '{"t":"m","x":"nan","y":0}',
                "[1]", "not json", "x" * 500, '{"t":"k","c":"KeyA","d":false}']:
        inj.handle(bad)
    assert len(sent) == n, "bad messages must send nothing"
    inj.handle('{"t":"w","d":99999}')
    assert sent[-1].u.mi.mouseData == 1200
    inj.release_all()
    ups = sent[n + 1:]
    assert len(ups) == 3 and {u.u.ki.wScan for u in ups if u.type == 1} == {0x48, 0x1D}
    assert all(u.u.ki.dwFlags & KEY_UP for u in ups if u.type == 1) and ups[-1].u.mi.dwFlags == 0x0004
    assert not inj.keys and not inj.buttons
    print("ok")
