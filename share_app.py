"""Screen Share: a simple window for designers. Press Start sharing, copy the link, send it to your lead."""
import ctypes
import secrets
import threading
import tkinter as tk
from tkinter import messagebox, ttk

import screen_share_rtc as rtc

BG, CARD, TEXT, MUTED = "#f4f5f7", "#ffffff", "#1d2330", "#6b7280"
BLUE, BLUE_DARK, RED, RED_DARK, GREEN = "#2d6cdf", "#2457b5", "#d93838", "#b42d2d", "#1f9d55"
FONT = "Segoe UI"


class App:
    def __init__(self, root):
        self.root = root
        self.sharing = False
        self.server_error = None
        rtc.TOKEN = None  # nobody can watch until Start is pressed
        threading.Thread(target=self.run_server, daemon=True).start()

        root.title("Screen Share")
        root.configure(bg=BG)
        root.resizable(False, False)
        root.protocol("WM_DELETE_WINDOW", self.quit)

        card = tk.Frame(root, bg=CARD, padx=28, pady=24, highlightthickness=1, highlightbackground="#e3e6eb")
        card.pack(padx=16, pady=16)

        tk.Label(card, text="Screen Share", font=(FONT, 18, "bold"), fg=TEXT, bg=CARD).pack(anchor="w")
        self.status = tk.Label(card, text="●  Not sharing", font=(FONT, 11), fg=MUTED, bg=CARD)
        self.status.pack(anchor="w", pady=(2, 16))

        self.button = tk.Button(card, text="Start sharing", font=(FONT, 13, "bold"), fg="white", bg=BLUE,
                                activebackground=BLUE_DARK, activeforeground="white", relief="flat", bd=0,
                                cursor="hand2", width=30, pady=10, command=self.toggle)
        self.button.pack(fill="x")

        tk.Label(card, text="Link to send", font=(FONT, 10, "bold"), fg=TEXT, bg=CARD).pack(anchor="w", pady=(20, 4))
        row = tk.Frame(card, bg=CARD)
        row.pack(fill="x")
        self.link = tk.StringVar(value="Press Start sharing to get a link")
        ttk.Entry(row, textvariable=self.link, state="readonly", font=(FONT, 10)).pack(
            side="left", fill="x", expand=True, ipady=4)
        self.copy = tk.Button(row, text="Copy link", font=(FONT, 10), fg=TEXT, bg="#e6e9ef", activebackground="#d5d9e2",
                              relief="flat", bd=0, padx=12, pady=5, cursor="hand2", state="disabled",
                              command=self.copy_link)
        self.copy.pack(side="left", padx=(8, 0))

        self.info = tk.Label(card, text="Your screen is private until you press Start sharing.", font=(FONT, 9),
                             fg=MUTED, bg=CARD, justify="left", wraplength=380)
        self.info.pack(anchor="w", pady=(16, 0))
        self.tick()

    def run_server(self):
        try:
            rtc.serve_in_background()
        except OSError as e:  # usually: the app is already open
            self.server_error = e

    def toggle(self):
        self.stop() if self.sharing else self.start()

    def start(self):
        if self.server_error:
            messagebox.showerror("Screen Share", "Screen Share is already open, or port %d is in use.\n\n%s"
                                 % (rtc.PORT, self.server_error))
            return
        self.status.config(text="●  Starting...", fg=MUTED)
        self.root.update_idletasks()
        if rtc.screen is None:  # created on first Start only, so nothing is captured before that
            rtc.screen, rtc.sound = rtc.Screen(), rtc.Sound()
        rtc.active.set()
        rtc.TOKEN = secrets.token_urlsafe(8)  # new link every time; old links stop working
        self.link.set(f"http://{rtc.lan_ip()}:{rtc.PORT}/?k={rtc.TOKEN}")
        self.sharing = True
        self.button.config(text="Stop sharing", bg=RED, activebackground=RED_DARK)
        self.copy.config(state="normal")
        sound = "with sound" if rtc.sound.name else "picture only (no sound found)"
        self.info.config(text="Send this link to your lead on WhatsApp or Teams. They open it in a browser "
                              f"on the office network. Main monitor is shared, {sound}.")
        self.tick()

    def stop(self):
        rtc.TOKEN = None
        rtc.active.clear()
        rtc.disconnect_all()
        self.sharing = False
        self.link.set("Press Start sharing to get a link")
        self.button.config(text="Start sharing", bg=BLUE, activebackground=BLUE_DARK)
        self.copy.config(state="disabled", text="Copy link")
        self.info.config(text="Stopped. Nobody can see your screen. The old link no longer works.")
        self.tick()

    def copy_link(self):
        self.root.clipboard_clear()
        self.root.clipboard_append(self.link.get())
        self.copy.config(text="Copied ✓")
        self.root.after(1500, lambda: self.sharing and self.copy.config(text="Copy link"))

    def tick(self):
        if self.sharing:
            n = rtc.watching()
            who = "nobody watching yet" if n == 0 else f"{n} watching"
            self.status.config(text=f"●  Sharing your screen  ·  {who}", fg=GREEN)
        else:
            self.status.config(text="●  Not sharing", fg=MUTED)
        if not getattr(self, "_ticking", False):  # one timer only, however often tick() is called
            self._ticking = True
            self.root.after(1000, self._next_tick)

    def _next_tick(self):
        self._ticking = False
        self.tick()

    def quit(self):
        if self.sharing:
            self.stop()
        self.root.destroy()


if __name__ == "__main__":
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)  # sharp text on scaled (125%/150%) screens
    except Exception:
        pass
    root = tk.Tk()
    App(root)
    root.mainloop()
