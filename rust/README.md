# PixShare 2 (Rust)

The Rust rewrite of PixShare. It lives on the `rust` branch and is **not released**: office PCs keep getting the
Python version (v1.x) until this one matches it feature for feature and passes the update test. Then it ships as v2.0.

## Why Rust

| | Python v1 | Rust v2 (measured) |
|---|---|---|
| App size | ~60 MB | 6 MB |
| CPU, 1080p30 moving picture | ~160% of one core (encoder alone) | ~75% of one core (capture + encode + send) |
| CPU, ordinary desktop | | ~19% of one core |
| Start-up | several seconds (unpacks Python) | instant |
| "Failed to load Python DLL" class of errors | possible | impossible (one native exe) |

## Design

```
capture (DXGI Desktop Duplication / ScreenCaptureKit)
   -> scale (fast_image_resize) -> H.264 (OpenH264, screen-content mode)
   -> broadcast to every viewer's WebRTC track (webrtc-rs)
HTTP (axum): /view /offer /bye /status /settings ... same routes and replies as v1
```

* **Same wire protocol as v1.** Routes, JSON fields, status codes and the discovery beacon match the Python
  version, so old and new PCs work together while the office updates. `viewer.html` is shared, not copied.
* **One encoder for all viewers.** The screen is captured and encoded once; nothing runs while nobody watches.
* **Key frames on demand.** Pictures start only once the connection is ready, and a viewer that loses packets asks
  for a fresh key frame (RTCP PLI/FIR, `src/keyframe.rs`).
* **Constrained Baseline H.264**, which every browser decodes, including Safari on iPhone.
* **No outside servers.** WebRTC uses no STUN/TURN; everything stays on the office network.

## Security rules (kept from v1, enforced in code and CI)

* Nothing is shown to anyone until the owner clicks **Allow**. The `--auto-allow` switch used by automated tests
  exists only in builds with the `test-hooks` feature; CI fails if a release build has it.
* Local development and tests listen on `127.0.0.1` only, so they never create Windows Firewall rules.
* CI runs `cargo fmt`, `clippy -D warnings`, unit tests, an end-to-end WebRTC viewer test and `cargo audit` on
  Windows, Apple-Silicon Mac and Intel Mac.

## Build and test

```
cargo build --release
cargo test --all-features
cargo build --release --features test-hooks
target/release/pixshare --host 127.0.0.1 --port 47813 --auto-allow --test-pattern
python tests/e2e_view.py http://127.0.0.1:47813
```

## Status

- [x] Video: capture, H.264, WebRTC to the existing viewer page (Windows); 1080p at 30 fps
- [x] CI on Windows and Mac
- [ ] Mac screen capture (ScreenCaptureKit)
- [ ] Owner window (Tauri, reusing `pixshare_ui.html`), discovery, Allow / Deny, quality settings
- [ ] Sound, annotations and marks layer, hide screen, send/save picture, remote control
- [ ] Firewall rules, updater bridge from v1.0.7, signed updates
- [ ] Security review, then v2.0
