"""Updates from GitHub Releases: the only place a new PixShare.exe can come from.

GitHub Actions builds each release and attaches PixShare.exe plus PixShare.exe.sha256.
The app checks for a newer release, downloads it over HTTPS, checks the SHA-256, then swaps itself and restarts.
"""
import hashlib
import json
import os
import platform
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

VERSION = "dev"  # GitHub Actions writes the release number here (e.g. "1.0.0") before building
REPO = "pixelcubepc05-lgtm/pixshare"
API = f"https://api.github.com/repos/{REPO}/releases/latest"
MAX_EXE_BYTES = 400 * 1024 * 1024
CHECK_EVERY = 6 * 3600
MAC = sys.platform == "darwin"
MAC_DMG = f"PixShare-mac-{'arm64' if platform.machine() == 'arm64' else 'x86_64'}.dmg"


def version_tuple(v):
    try:
        return tuple(int(x) for x in str(v).lstrip("v").split("."))
    except ValueError:
        return None


def is_newer(latest, current):
    a, b = version_tuple(latest), version_tuple(current)
    return bool(a and b and a > b)


def _get(url, limit, accept="application/octet-stream"):
    req = urllib.request.Request(url, headers={"User-Agent": "PixShare-updater", "Accept": accept})
    with urllib.request.urlopen(req, timeout=30) as r:  # https only: GitHub's certificate proves where it came from
        data = r.read(limit + 1)
    if len(data) > limit:
        raise ValueError("download too big")
    return data


class Updater:
    def __init__(self):
        self.exe = Path(sys.executable)
        # Only the built exe can replace itself; running from source (VERSION "dev") never updates.
        self.enabled = bool(getattr(sys, "frozen", False)) and version_tuple(VERSION) is not None
        self.latest = None   # {"version", "exe", "sha"} when a newer release exists
        self.status = None   # None, "downloading", or a message when it failed
        self.updated = False  # True on the first start after an update
        if self.enabled and MAC:
            # shortcut: a Mac updates by opening the new .dmg (no in-place swap yet), so "updated" = a newer
            # version than last run, remembered in Application Support.
            seen = Path.home() / "Library" / "Application Support" / "PixShare" / "last_version"
            try:
                self.updated = is_newer(VERSION, seen.read_text().strip())
            except OSError:
                pass
            try:
                seen.parent.mkdir(parents=True, exist_ok=True)
                seen.write_text(VERSION)
            except OSError:
                pass
            threading.Thread(target=self._check_loop, daemon=True).start()
        elif self.enabled:
            for old in self.exe.parent.glob("PixShare.old*.exe"):  # only an update leaves these behind
                self.updated = True
                try:
                    old.unlink()
                except OSError:
                    pass  # the old copy is still closing: removed next start
            threading.Thread(target=self._check_loop, daemon=True).start()

    def _check_loop(self):
        while True:
            try:
                self.latest = self.check()
            except Exception:
                pass  # offline, or GitHub busy: try again later
            time.sleep(CHECK_EVERY)

    @staticmethod
    def check():
        rel = json.loads(_get(API, 2 * 1024 * 1024, "application/vnd.github+json"))  # octet-stream here gets a 415
        tag = str(rel.get("tag_name", ""))
        assets = {a["name"]: a["browser_download_url"] for a in rel.get("assets", [])}
        if MAC:
            return {"version": tag.lstrip("v"), "dmg": assets[MAC_DMG]} if is_newer(tag, VERSION) and MAC_DMG in assets else None
        if not is_newer(tag, VERSION) or "PixShare.exe" not in assets or "PixShare.exe.sha256" not in assets:
            return None
        return {"version": tag.lstrip("v"), "exe": assets["PixShare.exe"], "sha": assets["PixShare.exe.sha256"]}

    def state(self):
        return {"version": VERSION, "updated": self.updated,
                "update": self.latest and {"version": self.latest["version"], "status": self.status, "manual": MAC}}

    def install(self, on_done):
        """Download, verify, swap the exe, start the new one, then call on_done() to close this one."""
        if MAC and self.latest:
            import webbrowser
            webbrowser.open(self.latest["dmg"])  # the browser downloads it; the user drags it into Applications
            return
        if not self.latest or self.status == "downloading":
            return
        self.status = "downloading"
        threading.Thread(target=self._install, args=(on_done,), daemon=True).start()

    def _install(self, on_done):
        new = self.exe.with_name("PixShare.new.exe")
        old = self.exe.with_name("PixShare.old.exe")
        try:
            want = _get(self.latest["sha"], 4096).decode().split()[0].lower()
            data = _get(self.latest["exe"], MAX_EXE_BYTES)
            if hashlib.sha256(data).hexdigest() != want:
                raise ValueError("the download doesn't match its fingerprint")
            new.write_bytes(data)
            try:
                old.unlink(missing_ok=True)
            except OSError:
                old = old.with_name(f"PixShare.old{int(time.time())}.exe")  # still locked: use a fresh name
            self.exe.rename(old)  # Windows lets a running exe be renamed, not overwritten
            try:
                new.rename(self.exe)
            except OSError:
                old.rename(self.exe)  # put the working one back
                raise
        except Exception as e:
            new.unlink(missing_ok=True)
            self.status = f"Update failed: {e}"
            return
        # Start the new copy a moment after this one has closed and freed its network port.
        subprocess.Popen(f'cmd /c ping -n 4 127.0.0.1 >nul & start "" "{self.exe}"', creationflags=0x08000000,
                         env=fresh_env())
        on_done()


def fresh_env():
    """Environment for starting PixShare.exe from PixShare.exe. Without this, PyInstaller's settings from this copy
    make the new one look for its files in this copy's temp folder, deleted as this one closes ("Failed to load
    Python DLL")."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("_PYI_", "_MEI"))}
    env["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
    return env


if __name__ == "__main__":  # self-check: python updater.py
    assert is_newer("v1.0.1", "1.0.0") and is_newer("1.10.0", "1.9.9") and not is_newer("1.0.0", "1.0.0")
    assert not is_newer("v1.0.1", "dev") and not is_newer("junk", "1.0.0")
    print("ok")
