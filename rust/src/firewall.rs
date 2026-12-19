//! Windows Firewall for PixShare, the same rules as the Python version (`firewall.py`), so an update keeps them:
//! open only to the office network, closed on public ones.
//!
//! `PixShare.exe --firewall` (admin: the installer and the window's Fix button, with one UAC prompt)
//!   - removes every rule Windows' "allow access?" prompt made for this exe (all ports, any address, often Public)
//!   - allows TCP <port> (the viewer page) and UDP (discovery and video) for this exe only, on Private and Domain
//!     networks only, and only from office addresses (local subnet and the private ranges)
//!   - blocks this exe on Public networks (cafes, hotels), which also stops Windows asking again there
//!
//! `--firewall --private-network` also switches networks marked Public to Private (the office network).
//! `--firewall-remove` takes the rules away again (uninstall).

use std::path::Path;
use std::process::Command;

pub const ALLOW: &str = "PixShare (office network)";
pub const BLOCK: &str = "PixShare (blocked on public networks)";
/// Phones on the office Wi-Fi may be on another subnet, so the private ranges too.
pub const OFFICE: &str = "localsubnet,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16";

pub fn rule_commands(exe: &Path, port: u16) -> Vec<Vec<String>> {
    let program = format!("program={}", exe.display());
    let base = |extra: &[&str]| -> Vec<String> {
        [
            "netsh",
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "dir=in",
            &program,
            "enable=yes",
        ]
        .iter()
        .chain(extra)
        .map(|s| s.to_string())
        .collect()
    };
    let (allow, block, office) = (
        format!("name={ALLOW}"),
        format!("name={BLOCK}"),
        format!("remoteip={OFFICE}"),
    );
    let tcp_port = format!("localport={port}");
    vec![
        [
            "netsh",
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=all",
            &program,
        ]
        .map(String::from)
        .to_vec(),
        base(&[
            &allow,
            "action=allow",
            "profile=private,domain",
            &office,
            "protocol=TCP",
            &tcp_port,
        ]),
        base(&[
            &allow,
            "action=allow",
            "profile=private,domain",
            &office,
            "protocol=UDP",
        ]),
        base(&[&block, "action=block", "profile=public"]),
    ]
}

fn run(args: &[String]) -> std::io::Result<std::process::Output> {
    let mut c = Command::new(&args[0]);
    c.args(&args[1..]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up
    }
    c.output()
}

fn ok(args: &[String]) -> bool {
    run(args).is_ok_and(|o| o.status.success())
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// Needs admin. 0 when every rule is in place.
pub fn apply(exe: &Path, port: u16, private_network: bool) -> i32 {
    let commands = rule_commands(exe, port);
    // the first one clears old rules; netsh calls it a failure when there were none (a new PC), so it doesn't count
    let _ = ok(&commands[0]);
    let failed = commands[1..].iter().filter(|c| !ok(c)).count();
    if private_network {
        ok(&strings(&[
            "powershell",
            "-NoProfile",
            "-Command",
            "Get-NetConnectionProfile | Where-Object NetworkCategory -eq 'Public' | Set-NetConnectionProfile -NetworkCategory Private",
        ]));
    }
    i32::from(failed > 0)
}

/// Needs admin. 0 when the rules are gone.
pub fn remove(exe: &Path) -> i32 {
    let program = format!("program={}", exe.display());
    i32::from(!ok(&strings(&[
        "netsh",
        "advfirewall",
        "firewall",
        "delete",
        "rule",
        "name=all",
        &program,
    ])))
}

/// What the window's firewall bar shows: our allow rule exists for this exe; a connected network is Public.
/// No admin needed.
pub fn state(exe: &Path) -> serde_json::Value {
    let rules = run(&strings(&[
        "netsh",
        "advfirewall",
        "firewall",
        "show",
        "rule",
        &format!("name={ALLOW}"),
        "verbose",
    ]))
    .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
    .unwrap_or_default()
    .contains(&exe.display().to_string().to_lowercase());
    let public = run(&strings(&[
        "powershell",
        "-NoProfile",
        "-Command",
        "(Get-NetConnectionProfile).NetworkCategory",
    ]))
    .map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .any(|w| w == "Public")
    })
    .unwrap_or(false);
    serde_json::json!({ "rules": rules, "public": public })
}

/// The window's Fix button: `exe --firewall` as admin (one UAC prompt). False if the person said No.
#[cfg(windows)]
pub fn fix_elevated(exe: &Path, port: u16, private_network: bool) -> bool {
    let args = format!(
        "--firewall --port {port}{}",
        if private_network { " --private-network" } else { "" }
    );
    crate::win::run_as_admin(exe, &args, std::time::Duration::from_secs(60)) == Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_are_what_we_mean() {
        let exe = Path::new(r"C:\Users\A B\AppData\Local\Programs\PixShare\PixShare.exe");
        let c = rule_commands(exe, 47800);
        let has = |i: usize, s: &str| c[i].iter().any(|a| a == s);
        assert!(c[0].last().unwrap().starts_with(r"program=C:\Users\A B") && has(0, "name=all"));
        for i in [1, 2] {
            assert!(
                has(i, "profile=private,domain") && has(i, &format!("remoteip={OFFICE}")) && has(i, "action=allow")
            );
        }
        assert!(has(1, "localport=47800") && has(1, "protocol=TCP"));
        assert!(has(2, "protocol=UDP") && !c[2].iter().any(|a| a.starts_with("localport")));
        assert!(has(3, "action=block") && has(3, "profile=public"));
        // same names as the Python version, so its rules are found and replaced, never doubled
        assert_eq!(ALLOW, "PixShare (office network)");
    }
}
