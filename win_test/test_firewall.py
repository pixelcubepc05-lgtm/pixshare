"""Real Windows Firewall check, on GitHub's throwaway Windows only (needs admin and changes firewall rules).
A fake PixShare.exe in a folder with spaces gets a broad "prompt" rule, then PixShare's rules replace it."""
import json
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import firewall  # noqa: E402

failed = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""), flush=True)
    ok or failed.append(name)


folder = Path(r"C:\Users\Public\Pix Share Test")
folder.mkdir(parents=True, exist_ok=True)
exe = str(folder / "PixShare.exe")
shutil.copy(sys.executable, exe)


def rules():
    ps = f"""Get-NetFirewallApplicationFilter -Program '{exe}' | Get-NetFirewallRule | ForEach-Object {{
      $p = $_ | Get-NetFirewallPortFilter; $a = $_ | Get-NetFirewallAddressFilter
      [pscustomobject]@{{name=$_.DisplayName; action="$($_.Action)"; profile="$($_.Profile)"; proto=$p.Protocol;
        port="$($p.LocalPort)"; remote=($a.RemoteAddress -join ',')}} }} | ConvertTo-Json -Compress"""
    out = subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True, text=True).stdout.strip()
    data = json.loads(out) if out else []
    return data if isinstance(data, list) else [data]


# what Windows' "allow access" prompt leaves behind: everything open on Public
subprocess.run(["netsh", "advfirewall", "firewall", "add", "rule", "name=pixshare.exe", "dir=in", "action=allow",
                f"program={exe}", "profile=public", "protocol=TCP"], check=True, capture_output=True)
check("broad prompt rule exists first", any(r["name"] == "pixshare.exe" for r in rules()))

check("--firewall exits 0", firewall.apply(exe, 47800) == 0)
check("running it twice is fine", firewall.apply(exe, 47800) == 0)
rs = rules()
print(json.dumps(rs, indent=1))
check("broad rule removed, exactly 3 PixShare rules", len(rs) == 3 and not any(r["name"] == "pixshare.exe" for r in rs), len(rs))
allow = [r for r in rs if r["action"] == "Allow"]
check("allow rules: Private+Domain only", len(allow) == 2 and all(r["profile"] == "Domain, Private" for r in allow),
      [r["profile"] for r in allow])
check("allow rules: office addresses only", all("LocalSubnet" in r["remote"] and "192.168.0.0" in r["remote"] for r in allow),
      [r["remote"] for r in allow])
check("TCP only on port 47800", any(r["proto"] == "TCP" and r["port"] == "47800" for r in allow))
check("UDP for discovery and video", any(r["proto"] == "UDP" for r in allow))
check("blocked on Public networks", any(r["action"] == "Block" and r["profile"] == "Public" for r in rs))
check("PixShare sees its rules", firewall.state(exe)["rules"])
check("removing works", firewall.remove(exe) == 0 and rules() == [] and not firewall.state(exe)["rules"])

print(f"\n{len(failed)} failed: {failed}" if failed else "\nall checks passed")
sys.exit(1 if failed else 0)
