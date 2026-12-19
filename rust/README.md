# PixShare 2 (Rust)

The Rust rewrite of PixShare. It lives on the `rust` branch and is **not released**: office PCs keep getting the
Python version (v1.x) until this one matches it feature for feature and passes the update test. Then it ships as v2.0.

## Why Rust

Measured on this repo's benchmark (`cargo test --release bench_ -- --ignored --nocapture`): a page of text
scrolling every frame, every frame encoded (none skipped). Ordinary screens change far less.

| | Python v1 (x264) | Rust v2 (OpenH264, 4 threads, slices) |
|---|---|---|
| App size | ~60 MB | 6 MB |
| 1080p30, scrolling text | 10.5 ms per frame, 63 ms CPU | 15 ms per frame |
| 1080p60 / 1440p30 | keeps up | keeps up |
| 4K30, scrolling text | keeps up (31 ms) | ~18 fps (55 ms); hardware encoder planned |
| Ordinary desktop, 1080p | | ~19% of one core |
| Start-up | several seconds (unpacks Python) | instant |
| "Failed to load Python DLL" class of errors | possible | impossible (one native exe) |

## Design

```
capture (DXGI Desktop Duplication; Mac: ScreenCaptureKit, planned)
   -> scale (fast_image_resize) -> H.264 (OpenH264, sliced on 4 threads)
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
* Local development and tests listen on `127.0.0.1` only and turn WebRTC's mDNS off, so they open no socket on the
  real network and never create Windows Firewall rules.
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
