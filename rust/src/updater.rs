//! Updates from GitHub Releases, the only place a new PixShare.exe can come from. Same files and steps as the
//! Python version (`updater.py`), so either one can update to the other:
//!
//! 1. every 6 hours, ask GitHub for the latest full release (betas are never "latest", so office PCs skip them);
//! 2. on Install: download `PixShare.exe` and `PixShare.exe.sha256` over HTTPS and check the fingerprint;
//! 3. run the download with `--self-test`: it must open its window and encode a picture, or nothing changes;
//! 4. swap: this exe becomes `PixShare.old.exe`, the new one takes its name; start it and close this one;
//! 5. the new copy deletes `PixShare.old*.exe` and shows "PixShare was updated".

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The release number, set from the tag when GitHub builds a release. Anything else is "dev" and never updates.
pub const VERSION: &str = match option_env!("PIXSHARE_VERSION") {
    Some(v) => v,
    None => "dev",
};
const API: &str = "https://api.github.com/repos/pixelcubepc05-lgtm/pixshare/releases/latest";
const EXE: &str = "PixShare.exe";
const SHA: &str = "PixShare.exe.sha256";
const MAX_EXE_BYTES: u64 = 400 * 1024 * 1024;
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
const SELF_TEST_TIME: Duration = Duration::from_secs(60);

/// `1.2.3`, `v1.2.3`, `1.2.3-beta.4` -> comparable key. A beta comes before its full release.
pub fn version_key(v: &str) -> Option<(u64, u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let (main, beta) = match v.split_once('-') {
        Some((main, tag)) => {
            let n = tag.strip_prefix("beta").map(|n| n.trim_start_matches('.'))?;
            (main, if n.is_empty() { 0 } else { n.parse().ok()? })
        }
        None => (v, u64::MAX),
    };
    let mut parts = main.split('.').map(|p| p.parse::<u64>().ok());
    let key = (parts.next()??, parts.next()??, parts.next()??, beta);
    parts.next().is_none().then_some(key)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((version_key(latest), version_key(current)), (Some(a), Some(b)) if a > b)
}

#[derive(Clone)]
struct Release {
    version: String,
    exe: String,
    sha: String,
}

#[derive(Default)]
struct Status {
    latest: Option<Release>,
    /// None, "downloading", or why it failed
    status: Option<String>,
}

#[derive(Clone)]
pub struct Updater(Arc<Inner>);

struct Inner {
    exe: PathBuf,
    enabled: bool,
    updated: bool,
    api: String,
    s: Mutex<Status>,
}

impl Updater {
    pub fn start() -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        // only a released Windows exe replaces itself (the Mac app updates through its .dmg, coming later)
        let enabled = cfg!(windows) && version_key(VERSION).is_some() && exe.is_file();
        let updated = enabled && remove_old_copies(&exe);
        let me = Self(Arc::new(Inner {
            exe,
            enabled,
            updated,
            api: api_url(),
            s: Mutex::default(),
        }));
        if enabled {
            let u = me.clone();
            std::thread::Builder::new()
                .name("pixshare-updates".into())
                .spawn(move || {
                    loop {
                        match u.check() {
                            Ok(found) => u.0.s.lock().unwrap().latest = found,
                            Err(e) => tracing::info!("update check: {e:#}"), // offline, or GitHub busy
                        }
                        std::thread::sleep(CHECK_EVERY);
                    }
                })
                .ok();
        }
        me
    }

    /// The window's version and update bar, in the Python version's shape.
    pub fn state(&self) -> Value {
        let s = self.0.s.lock().unwrap();
        json!({
            "version": VERSION,
            "updated": self.0.updated,
            "update": s.latest.as_ref().map(|r| json!({ "version": r.version, "status": s.status, "manual": false })),
        })
    }

    fn check(&self) -> Result<Option<Release>> {
        let body = get(
            &self.0.api,
            2 * 1024 * 1024,
            "application/vnd.github+json",
            Duration::from_secs(30),
        )?;
        let release: Value = serde_json::from_slice(&body)?;
        if release["draft"] == true || release["prerelease"] == true {
            return Ok(None);
        }
        let tag = release["tag_name"].as_str().unwrap_or("");
        if !is_newer(tag, VERSION) {
            return Ok(None);
        }
        let asset = |name: &str| {
            release["assets"].as_array()?.iter().find(|a| a["name"] == name)?["browser_download_url"]
                .as_str()
                .map(str::to_owned)
        };
        Ok(match (asset(EXE), asset(SHA)) {
            (Some(exe), Some(sha)) => Some(Release {
                version: tag.trim_start_matches('v').to_owned(),
                exe,
                sha,
            }),
            _ => None,
        })
    }

    /// Install: downloads, checks, swaps and restarts on a thread of its own; `close` ends this copy at the end.
    pub fn install(&self, close: impl FnOnce() + Send + 'static) {
        if !self.0.enabled {
            return; // a source build never replaces itself
        }
        let release = {
            let mut s = self.0.s.lock().unwrap();
            let Some(r) = s.latest.clone() else { return };
            if s.status.as_deref() == Some("downloading") {
                return;
            }
            s.status = Some("downloading".into());
            r
        };
        let me = self.clone();
        std::thread::spawn(move || match me.swap_in(&release) {
            Ok(()) => {
                restart(&me.0.exe);
                close();
            }
            Err(e) => {
                tracing::warn!("update failed: {e:#}");
                me.0.s.lock().unwrap().status = Some(format!("Update failed: {e}"));
            }
        });
    }

    fn swap_in(&self, r: &Release) -> Result<()> {
        let exe = &self.0.exe;
        let new = exe.with_file_name("PixShare.new.exe");
        let result = (|| {
            let want =
                String::from_utf8_lossy(&get(&r.sha, 4096, "application/octet-stream", Duration::from_secs(30))?)
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_lowercase();
            ensure!(
                want.len() == 64 && want.bytes().all(|c| c.is_ascii_hexdigit()),
                "bad fingerprint file"
            );
            let data = get(
                &r.exe,
                MAX_EXE_BYTES,
                "application/octet-stream",
                Duration::from_secs(600),
            )?;
            ensure!(
                hex(&Sha256::digest(&data)) == want,
                "the download doesn't match its fingerprint"
            );
            std::fs::write(&new, &data).context("couldn't save the download")?;
            self_test(&new)?;
            let mut old = exe.with_file_name("PixShare.old.exe");
            if std::fs::remove_file(&old).is_err() && old.exists() {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                old = exe.with_file_name(format!("PixShare.old{}.exe", stamp.as_secs())); // still locked
            }
            std::fs::rename(exe, &old).context("couldn't move this copy aside")?; // Windows allows renaming a running exe
            if let Err(e) = std::fs::rename(&new, exe) {
                let _ = std::fs::rename(&old, exe); // put the working one back
                bail!("couldn't put the new copy in place: {e}");
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        result
    }
}

/// The new copy must start (window, web view, encoder) before it may replace this one.
fn self_test(exe: &Path) -> Result<()> {
    let mut c = Command::new(exe);
    c.arg("--self-test");
    no_window(&mut c);
    let mut child = c.spawn().context("the new copy doesn't start")?;
    let end = Instant::now() + SELF_TEST_TIME;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "the new copy failed its self-test ({status})");
            return Ok(());
        }
        if Instant::now() > end {
            let _ = child.kill();
            bail!("the new copy didn't finish its self-test");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Starts the (new) exe a moment after this one has closed; it waits for the port too.
fn restart(#[cfg_attr(not(windows), allow(unused_variables))] exe: &Path) {
    let mut c = Command::new("cmd");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // as typed, quotes and all: cmd does its own parsing
        c.raw_arg(format!(
            "/c ping -n 3 127.0.0.1 >nul & start \"\" \"{}\"",
            exe.display()
        ));
    }
    no_window(&mut c);
    if let Err(e) = c.spawn() {
        tracing::warn!("couldn't start the new copy: {e}");
    }
}

fn no_window(_c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

/// Only an update leaves `PixShare.old*.exe` behind: true when there was one (this is the first start after it).
fn remove_old_copies(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let mut found = false;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with("pixshare.old") && name.ends_with(".exe") {
            found = true;
            let _ = std::fs::remove_file(entry.path()); // still closing: removed next start
        }
    }
    found
}

/// HTTPS only, through the PC's own certificates and proxy settings, at most `limit` bytes.
fn get(url: &str, limit: u64, accept: &str, timeout: Duration) -> Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("PixShare-updater")
        .https_only(!cfg!(feature = "test-hooks"))
        .timeout(timeout)
        .build()?;
    let response = client.get(url).header("Accept", accept).send()?.error_for_status()?;
    let mut data = Vec::new();
    response.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "download too big");
    Ok(data)
}

/// Release builds always ask GitHub; only test builds may point somewhere else (a local test server).
fn api_url() -> String {
    #[cfg(feature = "test-hooks")]
    if let Ok(url) = std::env::var("PIXSHARE_TEST_UPDATE_API") {
        return url;
    }
    API.to_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_like_the_python_updater() {
        assert!(is_newer("v1.0.1", "1.0.0") && is_newer("1.10.0", "1.9.9") && !is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("v1.0.1", "dev") && !is_newer("junk", "1.0.0") && !is_newer("1.0", "0.9.0"));
        assert!(is_newer("v2.0.0", "1.0.7"));
    }

    #[test]
    fn betas_come_before_their_release() {
        assert!(
            is_newer("2.0.0", "2.0.0-beta.3"),
            "a tester moves on to the full release"
        );
        assert!(is_newer("2.0.0-beta.2", "2.0.0-beta.1") && is_newer("2.0.0-beta.1", "1.0.7"));
        assert!(!is_newer("2.0.0-beta.9", "2.0.0") && !is_newer("2.0.0-rc1", "1.0.0"));
    }

    #[test]
    fn source_builds_never_update() {
        assert_eq!(VERSION, "dev", "tests run without a release number");
        let u = Updater::start();
        assert_eq!(u.state()["version"], "dev");
        assert!(u.state()["update"].is_null());
    }
}
