"""Real input check on a throwaway Windows (GitHub's runner): the injector really moves the mouse, clicks and types.
Never run this on your own PC: it moves your mouse and types."""
import ctypes
import json
import sys
import tkinter as tk
from ctypes import wintypes
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import control  # noqa: E402

ctypes.windll.shcore.SetProcessDpiAwareness(2)
u = ctypes.windll.user32
W, H = u.GetSystemMetrics(0), u.GetSystemMetrics(1)
inj = control.Injector()
failed = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""), flush=True)
    ok or failed.append(name)


def msg(**m):
    inj.handle(json.dumps(m))


def key(code):
    msg(t="k", c=code, d=True)
    msg(t="k", c=code, d=False)


root = tk.Tk()
root.geometry(f"500x120+{W // 4}+{H // 4}")
root.attributes("-topmost", True)
entry = tk.Entry(root, font=("Segoe UI", 16))
entry.pack(fill="x", padx=20, pady=30)
clicks = []
entry.bind("<Button-1>", lambda e: clicks.append(1))


def run():
    try:
        msg(t="m", x=0.5, y=0.5)
        p = wintypes.POINT(); u.GetCursorPos(ctypes.byref(p))
        check("mouse moves to the middle of the screen", abs(p.x - W // 2) <= 2 and abs(p.y - H // 2) <= 2, f"{p.x},{p.y} of {W}x{H}")
        root.update()
        ex, ey = entry.winfo_rootx() + 30, entry.winfo_rooty() + entry.winfo_height() // 2
        msg(t="b", b=0, d=True, x=ex / W, y=ey / H)
        msg(t="b", b=0, d=False, x=ex / W, y=ey / H)
        root.after(400, type_text)
    except Exception as e:
        check("mouse", False, repr(e)); root.quit()


def type_text():
    check("click lands on the text box", bool(clicks))
    for c in ("KeyH", "KeyI"):
        key(c)
    msg(t="k", c="ShiftLeft", d=True); key("KeyA"); msg(t="k", c="ShiftLeft", d=False)
    key("ArrowLeft"); key("Digit1")  # arrow must move the cursor (extended key), not type a number
    msg(t="k", c="ControlLeft", d=True)  # held when control ends: release_all must let go
    inj.release_all()
    root.after(500, finish)


def finish():
    text = entry.get()
    check("typing, Shift and arrow keys", text == "hi1A", repr(text))
    check("Ctrl let go after control ends", not (u.GetAsyncKeyState(0x11) & 0x8000))
    root.quit()


root.after(800, run)
root.after(15000, root.quit)
root.mainloop()
print(f"\n{len(failed)} failed: {failed}" if failed else "\nall checks passed")
sys.exit(1 if failed else 0)
