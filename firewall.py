"""Windows Firewall for PixShare: open only to the office network, closed on public ones.

PixShare.exe --firewall          (run as admin: the installer and the window's Fix button do this, with one UAC prompt)
  - removes every rule Windows' "allow access?" prompt made for this exe (all ports, any address, often Public)
  - allows TCP <port> (the viewer page) and UDP (discovery and video; WebRTC picks random UDP ports) for this exe only,
    on Private and Domain networks only, and only from office addresses (local subnet and the private ranges)
  - blocks this exe on Public networks (cafes, hotels), which also stops Windows asking again there
PixShare.exe --firewall --private-network   also switches networks marked Public to Private (the office network)
PixShare.exe --firewall-remove   takes the rules away again (uninstall)
"""
import ctypes
import subprocess
import sys

ALLOW = "PixShare (office network)"
BLOCK = "PixShare (blocked on public networks)"
OFFICE = "localsubnet,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16"  # phones on office Wi-Fi may be on another subnet
NO_WINDOW = 0x08000000


def _run(args):
    return subprocess.run(args, capture_output=True, text=True, creationflags=NO_WINDOW)


def rule_commands(exe, port):
    rule = ["netsh", "advfirewall", "firewall", "add", "rule", "dir=in", f"program={exe}", "enable=yes"]
    return [["netsh", "advfirewall", "firewall", "delete", "rule", "name=all", f"program={exe}"],
            rule + [f"name={ALLOW}", "action=allow", "profile=private,domain", f"remoteip={OFFICE}",
                    "protocol=TCP", f"localport={port}"],
            rule + [f"name={ALLOW}", "action=allow", "profile=private,domain", f"remoteip={OFFICE}", "protocol=UDP"],
            rule + [f"name={BLOCK}", "action=block", "profile=public"]]


def apply(exe, port, private_network=False):
    """Needs admin. Returns 0 when every rule is in place."""
    failed = sum(_run(c).returncode != 0 for c in rule_commands(exe, port))
    if private_network:
        _run(["powershell", "-NoProfile", "-Command",
              "Get-NetConnectionProfile | Where-Object NetworkCategory -eq 'Public' | Set-NetConnectionProfile -NetworkCategory Private"])
    return 1 if failed else 0


def remove(exe):
    return _run(["netsh", "advfirewall", "firewall", "delete", "rule", "name=all", f"program={exe}"]).returncode


def state(exe):
    """{"rules": our allow rule exists for this exe, "public": a connected network is marked Public}. No admin needed."""
    out = _run(["netsh", "advfirewall", "firewall", "show", "rule", f"name={ALLOW}", "verbose"]).stdout.lower()
    cats = _run(["powershell", "-NoProfile", "-Command", "(Get-NetConnectionProfile).NetworkCategory"]).stdout.split()
    return {"rules": exe.lower() in out, "public": "Public" in cats}


class _SHELLEXECUTEINFO(ctypes.Structure):
    _fields_ = [("cbSize", ctypes.c_uint32), ("fMask", ctypes.c_ulong), ("hwnd", ctypes.c_void_p),
                ("lpVerb", ctypes.c_wchar_p), ("lpFile", ctypes.c_wchar_p), ("lpParameters", ctypes.c_wchar_p),
                ("lpDirectory", ctypes.c_wchar_p), ("nShow", ctypes.c_int), ("hInstApp", ctypes.c_void_p),
                ("lpIDList", ctypes.c_void_p), ("lpClass", ctypes.c_wchar_p), ("hkeyClass", ctypes.c_void_p),
                ("dwHotKey", ctypes.c_uint32), ("hIcon", ctypes.c_void_p), ("hProcess", ctypes.c_void_p)]


def fix_elevated(exe, port, private_network):
    """Runs `exe --firewall` as admin (Windows asks with a UAC prompt) and waits. False if the user said No."""
    params = f"--firewall --port {int(port)}" + (" --private-network" if private_network else "")
    info = _SHELLEXECUTEINFO(cbSize=ctypes.sizeof(_SHELLEXECUTEINFO), fMask=0x40, lpVerb="runas", lpFile=exe,
                             lpParameters=params, nShow=0)  # 0x40: keep the process handle so we can wait
    if not ctypes.windll.shell32.ShellExecuteExW(ctypes.byref(info)):
        return False  # UAC declined (or cancelled)
    ctypes.windll.kernel32.WaitForSingleObject(ctypes.c_void_p(info.hProcess), 60000)
    code = ctypes.c_ulong()
    ctypes.windll.kernel32.GetExitCodeProcess(ctypes.c_void_p(info.hProcess), ctypes.byref(code))
    ctypes.windll.kernel32.CloseHandle(ctypes.c_void_p(info.hProcess))
    return code.value == 0


if __name__ == "__main__":  # self-check: the rules are what we mean (nothing is changed)
    cmds = rule_commands(r"C:\Users\A B\AppData\Local\Programs\PixShare\PixShare.exe", 47800)
    assert cmds[0][-1].startswith("program=C:\\Users\\A B") and "name=all" in cmds[0]  # removes the prompt's rules first
    assert all("profile=private,domain" in c and f"remoteip={OFFICE}" in c for c in cmds[1:3])
    assert "localport=47800" in cmds[1] and "protocol=UDP" in cmds[2] and not any(a.startswith("localport") for a in cmds[2])
    assert "action=block" in cmds[3] and "profile=public" in cmds[3]
    print("ok")
    sys.exit(0)
