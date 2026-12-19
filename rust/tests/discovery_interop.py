"""Old and new PCs must find each other: a Python-PixShare beacon and the Rust app on the real network.

Runs on GitHub's runners only (it listens on all addresses, which would make Windows Firewall ask on a desk PC).
Usage: python discovery_interop.py http://127.0.0.1:47800   (the Rust app built with --features test-hooks)
"""
import json
import socket
import sys
import time
import urllib.request

base = sys.argv[1]
PORT = 47801
failures = []


def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok:
        failures.append(what)


def lan_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("10.255.255.255", 1))
        return s.getsockname()[0]
    finally:
        s.close()


# listen like the Python version does (SO_REUSEADDR: the Rust app listens on the same port)
rx = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
rx.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
if hasattr(socket, "SO_REUSEPORT"):  # Mac: both sockets must allow sharing the port
    rx.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
rx.bind(("", PORT))
rx.settimeout(1)

# 1. the Rust app's beacon reads as a Python PixShare expects it
rust = None
end = time.time() + 10
while time.time() < end and rust is None:
    try:
        data, (ip, _) = rx.recvfrom(2048)
    except socket.timeout:
        continue
    m = json.loads(data)
    if m.get("app") == "pixshare" and m.get("name") == "CI PC":
        rust = m
check(rust is not None, "the Rust app announces itself")
if rust:
    check(rust.get("v") == 1 and isinstance(rust.get("id"), str) and len(rust["id"]) == 8, f"beacon fields {rust}")
    check(isinstance(rust.get("port"), int) and 0 < rust["port"] < 65536, "beacon port is a number")

# 2. a Python PixShare's beacon shows up in the Rust app's list of PCs
beacon = json.dumps({"app": "pixshare", "v": 1, "id": "pyc0ffee", "name": "Python PC", "port": 47800}).encode()
peers = []
end = time.time() + 10
while time.time() < end:
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as tx:
        tx.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        tx.bind((lan_ip(), 0))
        tx.sendto(beacon, ("255.255.255.255", PORT))
    state = json.load(urllib.request.urlopen(f"{base}/test/state"))
    peers = state["peers"]
    if any(p["name"] == "Python PC" for p in peers):
        break
    time.sleep(1)
found = [p for p in peers if p["name"] == "Python PC"]
check(len(found) == 1, f"the Rust app lists the Python PC ({peers})")
if found:
    check(found[0]["id"] == "pyc0ffee" and found[0]["port"] == 47800, "with its id and port")
check(all(p["name"] != "CI PC" for p in peers), "the Rust app doesn't list itself")

print("\nALL PASSED" if not failures else f"\n{len(failures)} FAILED")
sys.exit(1 if failures else 0)
