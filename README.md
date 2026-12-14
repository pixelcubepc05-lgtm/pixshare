# PixShare: brief for redesigning the UI

PixShare is a Windows desktop app for viewing other people's screens on an office network (LAN). A design lead uses it to watch designers' screens (artwork, animation) live. Anyone can view anyone else's screen, but **the owner must press Allow every time**. Sound is shared too.

- No internet, no accounts, no server. PCs find each other on the local network.
- Video: WebRTC, H.264, up to 4K / 60 fps (default 1080p / 30 fps), with the PC's sound.
- Phones can view too, through a normal browser link (no app).
- The users are designers who don't code. The UI must be very simple and obvious.

This brief is for whoever designs a new UI. **Only the two HTML files change.** The Python backend stays as it is, so the HTML must keep the contracts in [What the UI must keep](#what-the-ui-must-keep).

---

## Files

| File | What it is | Redesign? |
|---|---|---|
| `pixshare_ui.html` | **Main window** of the desktop app | ✅ Yes |
| `viewer.html` | **Viewer**: the page that shows someone's screen (in a window of the app, or in a phone browser) | ✅ Yes |
| `pixshare.py` | Backend: network discovery, Allow/Deny, viewer list, opens windows | ❌ No |
| `overlay.py` | The see-through layer that shows viewers' marks on the owner's screen | ❌ No |
| `screen_share_rtc.py` | Screen + sound capture and video streaming | ❌ No |
| `pixshare.ico` | App icon (violet→cyan gradient tile with a white monitor) | Optional |
| `ui_preview.py` | Shows `pixshare_ui.html` in a browser with fake data (no backend needed) | Tool |
| `dist/PixShare.exe` | The built app (one file, ~70 MB) | Rebuilt after changes |
| `screen_share.py`, `share_app.py` | Older versions, not used by PixShare | Ignore |

### Technical limits for the HTML
- Each file is **one self-contained HTML file**: inline CSS and JS, no build step, no npm, no React. Plain HTML/CSS/JS only.
- **No internet**: no Google Fonts, no CDNs, no remote images. Use system fonts (`"Segoe UI Variable", "Segoe UI", system-ui`) and inline SVG icons.
- The main window runs in **Microsoft Edge WebView2** (Chromium), so modern CSS is fine (grid, `backdrop-filter`, `:has()`, nesting).
- `viewer.html` also runs in **phone browsers** (Chrome on Android, Safari on iPhone), so it must be responsive and touch-friendly.
- Window size: opens at **1060×700**, minimum **780×520**. The viewer window opens at 1280×760 and can go full screen.
- Sinhala text renders fine, if you want Sinhala labels.

---

## The people and the flow

1. Everyone opens PixShare on their own PC. Each PC appears in everyone else's **"Online now"** list within ~2 seconds.
2. The lead clicks **View screen** on "Nimal Design".
3. Nimal's PixShare jumps to the front, beeps, and shows **"Lead PC wants to view your screen"** with **Allow / Deny** and a 30-second countdown. No answer means Deny.
4. If allowed, a viewer window opens on the lead's PC with Nimal's live screen and sound. Nimal sees a red **"Lead PC is viewing your screen"** banner and the lead in a **"Watching you"** list with a **Stop** button.
5. The lead can change **Quality** and **FPS** live, turn sound on, and go full screen.
6. Closing the viewer, or Nimal pressing Stop, ends it. The other side sees that it ended.

Phone: copy a PC's link (📱 button, or **Copy link** under "Your screen link"), open it on a phone on the same WiFi, type your name once, and wait for Allow.

---

## Screen 1: Main window (`pixshare_ui.html`)

### What it must show
| Area | Content | States |
|---|---|---|
| **Header** | Logo, "PixShare", **your name** (editable: pencil → text field, Enter saves, Esc cancels, max 40 chars) | |
| **Privacy banner** | "*Name* is viewing your screen" / "*N* people are viewing your screen". Must be very visible (red/live). | Hidden when nobody is watching |
| **Error** | Text from `state.error` (e.g. "PixShare is already open"/port busy) | Hidden when `null` |
| **Online now** | Count + search box + one **card per PC**: avatar (initials, colour from name), name, IP, online dot, **View screen** button, **📱 copy phone link** button | Empty state "Looking for PCs…" · No search match · 1 to ~30 PCs |
| **Your screen link** | Your own link (`http://<me.ip>:<me.port>/view`) + **Copy link** button | |
| **Watching you** | One row per viewer: avatar, name, IP, how long ("3 min"), **Stop** button. While a viewer draws on your screen: "Drawing on your screen" + **Hide**/**Show**, and their numbered comments underneath | Empty: "Your screen is private. Nobody can view it unless you press Allow." |
| **How it works** | 3 short tips | |
| **Footer** | "This PC: 192.168.1.17" | |
| **Allow/Deny popup** | Modal over everything: avatar, "**Name** wants to view your screen", "From *IP* · they will see your main monitor and hear your PC's sound", countdown bar + "Declines automatically in *N*s", **Deny** + **Allow** (Allow focused, Esc = Deny), "+2 more waiting" if several | Shown while `state.requests` is not empty |
| **Reviews** | Finished pictures a viewer sent (name, number of comments, time, unread dot). A new one pops up as a large modal: picture, numbered comments, **Show in folder**, **Save as…**, **Close**. The Allow/Deny popup always stays on top of it. | Empty: "When someone draws on your screen and presses Send picture, it shows here." |
| **Toast** | Short messages: "Link copied", "Asking for permission…", "Stopped", "That PC just went offline" | |

### Data: `await pywebview.api.state()`
Call it about every **700 ms** (polling). Returns:
```json
{
  "me":    {"name": "Lead PC", "ip": "192.168.1.17", "port": 47800},
  "error": null,
  "peers": [
    {"id": "a1b2c3d4e5f6a7b8", "name": "Nimal Design", "ip": "192.168.1.21", "port": 47800}
  ],
  "requests": [
    {"rid": "9f8e7d6c", "name": "Kasun Perera", "ip": "192.168.1.22", "left": 24}
  ],
  "viewers": [
    {"vid": "0a1b2c3d4e5f6a7b", "name": "Nimal Design", "ip": "192.168.1.21", "secs": 190,
     "marks": true, "hidden": false, "comments": [{"n": 1, "text": "Logo too small"}]}
  ],
  "reviews": [
    {"fid": "e945ba2b", "name": "Lead PC", "ip": "192.168.1.17", "secs": 12,
     "comments": [{"n": 1, "text": "Logo too small"}], "file": "Review 2026-12-09 12-29-12 e945ba2b.png"}
  ]
}
```
- `peers`: other PCs online now, sorted by name. A PC disappears ~6 s after it closes.
- `requests`: people waiting for your Allow/Deny. `left` = seconds until auto-deny (30 → 0).
- `viewers`: people watching you now. `secs` = seconds since they started. `marks`: their marks are on your screen now. `hidden`: you hid them. `comments`: their comment pins (`text` is untrusted: escape it).
- `reviews`: finished pictures sent to you this session, newest first. Saved in **Pictures\PixShare Reviews** (PNG, plus a `.txt` with the comments). A new one should pop up by itself.
- `error`: string or `null`.

### Actions: `pywebview.api.*` (all return Promises)
| Call | When | Returns |
|---|---|---|
| `state()` | Polling | object above |
| `answer(rid, allow)` | Allow → `true`, Deny → `false` | – |
| `stop_viewer(vid)` | Stop button in "Watching you" | – |
| `rename(name)` | Name edited | the saved name (trimmed, max 40) |
| `view(peer_id)` | View screen button. The app opens the viewer window itself. | `true`, or `false` if that PC went offline |
| `copy_phone_link(peer_id)` | 📱 button. Copies that PC's link to the clipboard. | the URL, or `null` if offline |
| `copy_my_link()` | Copy link button | your URL |
| `review_image(fid)` | Showing a review picture | `data:image/png;base64,…` (use as `<img src>`), or `null` |
| `open_review(fid)` | "Show in folder" | opens Explorer with the file selected |
| `save_review(fid)` | "Save as…" | opens a Save dialog and copies the picture; returns the new path, or `null` if cancelled |
| `hide_marks(vid, hidden)` | Hide / Show in "Watching you" | – (the viewer is told on their next mark) |
| `set_hidden(hidden)` | Hide my screen / Show my screen (red bar) | the new state. While hidden, viewers get a heavy blur and silence (made on this PC, so the real picture never leaves it) and `/snapshot` is refused. **Ctrl+Alt+Shift+H** does the same (not Ctrl+Shift+H, which Figma, Photoshop and VS Code use) from anywhere (`state.hotkey` is true when PixShare got that shortcut) |
| `save_picture(vid)` | Save picture in "Watching you" | the review's fid (it opens like a sent picture, titled "Your screen with X's marks", `mine: true`), or `null` |
| `stop_control()` | Stop control (red bar) | nothing. Takes the mouse and keyboard back from whoever controls this PC and lets go of any key they held. Hiding the screen (button or Ctrl+Alt+Shift+H) also ends control, and it is not given back on Show |

- The API is ready only after the `pywebviewready` event: `window.addEventListener("pywebviewready", () => { api = window.pywebview.api; ... })`.
- **Security:** names come from other PCs, so they are untrusted. Always insert them with `textContent` or escape them. Never put a raw name into `innerHTML`.
- Don't rebuild the whole list every 700 ms if nothing changed (it kills hover states and focus). Compare first.

---

## Screen 2: Viewer (`viewer.html`)

Served by the **owner's** PixShare at `http://<owner-ip>:<port>/view?name=<viewer name>`. It opens inside the app (name already in the URL) or on a phone (no name, so ask for it).

### States (only one visible at a time)
| State | When | Content |
|---|---|---|
| **Ask name** | No `?name=` and none saved (phones, first time) | Owner avatar, "View *Owner*'s screen", name field, **Ask to view** |
| **Waiting** | Request sent | Owner avatar with spinner ring, "Waiting for *Owner*", "They need to press Allow on their PC", **Cancel** |
| **Live** | Allowed and connected | Full-window video + floating top bar (auto-hides after 2.5 s without mouse/touch) |
| **Message** | Ended / problem | Title + text + **Ask again**. Cases: "Request declined" · "No answer" (timeout) · "Can't reach *Owner*" · "Request cancelled" · "*Owner* stopped sharing" |

### Live top bar
- Red live dot + owner name
- Live readout: "1920×1080 · 30 fps"
- **Quality** menu: 4K, 1440p, **1080p** (default), 720p, 540p, 360p. Values `2160, 1440, 1080, 720, 540, 360`.
- **FPS** menu: 60, **30** (default), 24, 15, 10
- **Sound on / Mute** (video starts muted because browsers block autoplay with sound; shown once an audio track arrives)
- **Full screen** (also the F key)
- **Annotate** (also the R key): draw on the owner's screen (see below)
- **Stop**: ends viewing (`sendBeacon('/bye?vid=…')`), shows "You stopped viewing"
- Must stay readable on top of any screen content (e.g. dark glass) and work on a phone in portrait and landscape.

### Annotate (like Zoom / Meet annotation)
The video keeps playing. A see-through `<canvas>` sits exactly on the video picture, sized to the owner's real screen (`screen` from `/offer`, e.g. 2560×1440). The live bar hides while drawing.
- Toolbar (bottom): **Select** (V; move a mark, Delete removes it), **Pen** (P), **Shapes** (S; menu: Line, Arrow, Rectangle, Ellipse, **Step** = numbered circle 1, 2, 3…), **Text** (T), **Comment** (C; Figma-style numbered pin with a card), 6 colours, **Undo** (Ctrl+Z), **Redo** (Ctrl+Y / Ctrl+Shift+Z), **Remove all**, **Send picture**, **Done** (removes your marks from their screen; Esc only closes a menu or deselects, so marks are never lost by accident).
- Every change (and each stroke while it is drawn) goes to `POST /annotate?vid=<vid>` as `multipart/form-data`: `image` = the marks only, transparent, WebP (or PNG where the browser can't make WebP), and `comments` = JSON `[{"n": 1, "text": "…"}]`. One upload at a time, always the latest marks. Reply: `{"hidden": bool, "onVideo": bool}`; `403` = not viewing any more.
- `hidden`: the owner pressed Hide. Show a red note. `onVideo`: the owner's Windows can't keep the marks out of screen capture (before Windows 10 2004), so the canvas goes invisible and you see the marks inside the video instead.
- **Owner side:** the marks appear on their main monitor in a click-through, always-on-top layer that is left out of screen capture, so they never show twice in the video. They disappear on Done, Stop, or when the viewer leaves. Nothing is saved unless the viewer presses **Send picture**.
- **Send picture**: waits until the owner has your latest marks, then `POST /snapshot?vid=<vid>` (no body). The owner's PixShare builds the picture itself from its **full-resolution screen capture** (not the compressed video) plus your marks, saves a lossless PNG, and pops it up. `200` = sent, `409` = the owner has hidden their screen. You can keep drawing afterwards.
- **Hidden screen**: every 1.5 s the page asks `GET /status?vid=<vid>` → `{"hidden": bool, "control": "on"|"asking"|"off"}` and shows "OWNER hid their screen for a moment" over the blurred video.
- PixShare's own main window is kept out of screen capture (Windows 10 2004+), so viewers and saved pictures never show it.
- Marks are stored as objects (not pixels) and redrawn, so Select/Undo/Redo work. Line widths and text size scale with the screen size.

### What the viewer JS must keep
```js
const OWNER = /*OWNER*/"";   // the server replaces /*OWNER*/"" with the owner's name. Keep this exact text.
```
- WebRTC flow (keep the logic as it is, restyle freely):
  1. `new RTCPeerConnection({iceServers: []})`, two recvonly transceivers (`video`, `audio`), wait for ICE gathering to complete.
  2. `POST /offer` with body `{sdp, type, name}`. The request **stays open up to 30 s** while the owner decides (use an `AbortController` for Cancel).
     - `200` → `{sdp, type, vid, screen}`: call `setRemoteDescription`, keep `vid` and `screen` (`[width, height]` of the owner's monitor).
     - `403` → `{"error": "denied"}` or `{"error": "timeout"}`.
     - Network error → "Can't reach".
  3. Connection state `failed / closed / disconnected` → "*Owner* stopped sharing".
- Quality/FPS change: `POST /settings?vid=<vid>&height=<h>&fps=<f>` (only values from the lists above, otherwise 400). Saved in `localStorage` (`pixshareHeight`, `pixshareFps`) and sent again on connect.
- Name saved in `localStorage.pixshareName`.
- On close: `navigator.sendBeacon('/bye?vid=' + vid)` in `pagehide`, so the owner's list updates at once.
- `<video autoplay playsinline muted>`: `playsinline` and `muted` are required for iPhone/autoplay.

---

## What the UI must keep
1. `pixshare_ui.html` uses only `window.pywebview.api` (the 13 calls above), after `pywebviewready`.
2. `viewer.html` contains the literal text `/*OWNER*/""` exactly once.
3. `viewer.html` keeps the endpoints `/offer`, `/settings`, `/bye`, `/annotate`, `/snapshot`, `/status`, `/control`, `/control/stop` and their behaviour, and opens the `control` data channel before its offer.
4. Untrusted names are never inserted as HTML.
5. No external resources (fonts, CDNs, images from the internet).
6. File names stay `pixshare_ui.html` and `viewer.html`.

## Current look (for reference)
Dark, calm, "pro tool" style:
- Background `#0b0d12`, panels `#12151d`, cards `#171b25`, borders `#252b3a`
- Text `#eef0f6`, muted `#8b93a7`
- **Brand gradient** `#7c5cff → #22d3ee` (violet → cyan) for primary buttons, logo, accents
- Success `#22c55e` (online, private), danger `#f04452` (live banner, Stop)
- Rounded corners 10–18 px, Segoe UI Variable

Feel free to change the look completely; the brand gradient and the icon are the only identity so far.

---

## Trying a new design

**Main window without the backend** (fake PCs, requests and viewers):
```
python ui_preview.py
```
Then open:
- `http://127.0.0.1:47890/`: normal (4 PCs online)
- `http://127.0.0.1:47890/?req#req`: with an Allow/Deny popup
- `http://127.0.0.1:47890/?v#view`: someone is watching you
- `http://127.0.0.1:47890/?e#empty`: nobody online
- `http://127.0.0.1:47890/?m#view-marks`: someone is drawing on your screen, with comments
- `http://127.0.0.1:47890/?r#rv`: a finished review picture just arrived

**Viewer states without a backend:** open `viewer.html` from disk in Chrome. It shows "Can't reach". In the DevTools console, switch states with `show("askName")`, `show("waiting")`, `message("Request declined", "…")`, or `show(null)` (live bar).

**The real app** (needs Python + `pip install aiortc av dxcam aiohttp soundcard pywebview`). Two copies on one PC see each other:
```
python pixshare.py --port 47810 --name "Lead PC"
python pixshare.py --port 47811 --name "Nimal Design"
```

**Build the exe** (from this folder):
```
python -m PyInstaller --onefile --windowed --name PixShare --icon pixshare.ico --add-data "pixshare_ui.html;." --add-data "viewer.html;." --exclude-module cv2 --exclude-module tkinter --collect-all aiortc --collect-all av --collect-all dxcam --collect-all aioice --collect-all soundcard --collect-all webview --collect-all clr_loader --collect-all pythonnet pixshare.py
```
Close any running PixShare.exe first, or the build fails with "Access denied".

## Remote control (Windows owners)

A viewer presses **Request control**; the owner gets a second Allow box ("X wants to control your PC"). After Allow, the viewer's mouse, clicks, wheel and keys reach the owner's PC (`control.py`, `SendInput`), and the owner can keep using their own mouse too.
- **Transport:** a WebRTC data channel named `control`, opened by the viewer before the offer (encrypted like the video). Input counts only from the viewer whose `vid` was allowed, and never while the screen is hidden. Messages are checked and clamped (`control.py` lists the format).
- **One controller at a time.** `POST /control?vid=` asks (409 busy/hidden, 403 denied/timeout, 501 on a Mac owner); `POST /control/stop?vid=` gives it back.
- **The owner always knows and can take it back:** the window's red bar says "X is controlling your PC" with **Stop control**; a red strip at the top of the screen says the same (drawn on the marks layer, so viewers don't see it). Stop control, Hide my screen / **Ctrl+Alt+Shift+H**, or the viewer leaving end it at once, and any key or button still held is released.
- **While someone controls, Allow is greyed out** (they could click it themselves); new requests wait until control ends.
- **Limits:** admin windows (UAC prompts, Task Manager, apps run as administrator) ignore it, as Windows protects them; Ctrl+Alt+Del can't be sent; keys the viewer's browser keeps (Alt+Tab, the Windows key) stay on the viewer's PC; keys go by position, so both PCs should use the same keyboard layout; phones can't control. Not on Mac yet.
- Tests: `python control.py` (no real input), and `win_test/test_control.py` with real input on GitHub's Windows only (`windows-test.yml`).

## Security

**Windows Firewall** (`firewall.py`). `PixShare.exe --firewall` (admin) replaces whatever Windows' "allow access?" prompt made for this exe with:
- **Allow** TCP 47800 (the viewer page) and UDP (discovery and video; WebRTC uses random UDP ports) for this exe only, on **Private and Domain networks only**, from **office addresses only** (local subnet, 10/8, 172.16/12, 192.168/16).
- **Block** on **Public** networks (cafes, hotels), which also stops Windows prompting there.

The setup runs it once (one UAC prompt; say No and it still installs) and uninstall removes the rules. PCs that got PixShare by update, or a network marked Public, see a red bar in the window with **Fix**: one UAC prompt, and if the network is marked Public it is switched to Private (do that at the office only). Tests: `python firewall.py`, and `win_test/test_firewall.py` on GitHub's Windows only.

**In the app** (`guard` middleware and `Backend._ask`):
- Requests are accepted only from private (office) addresses, and POSTs only from PixShare's own pages (another website can't make a browser send them).
- Pages send `X-Frame-Options: DENY`, `frame-ancestors 'none'`, `nosniff` and `no-referrer`.
- One request per address at a time, a 30 s pause after a Deny or no answer, and at most 5 boxes waiting, so nobody can flood the owner until something is allowed by accident. Allow is never focused and ignores clicks for its first second, so typing in another app can't press it.
- The box shows the asking PC's own name (from its discovery beacon) next to its address, because the person's name is typed by them. "Not a PixShare PC we can see" means: check before allowing.

**Known limits:**
- The handshake (`/offer`) is plain HTTP on the office network: video, sound and control are encrypted (DTLS-SRTP / SCTP), but someone on the same network who can intercept traffic could interfere with the handshake.
- Updates are checked with a SHA-256 from the same GitHub release: that catches broken downloads, not a hacked GitHub account, so keep two-factor sign-in on the account that publishes releases.
- The exe isn't code-signed, so SmartScreen warns on first run ("More info > Run anyway") until it's signed with a paid certificate.

## Network facts (for help text in the UI)
- Ports: **TCP 47800** (viewer page + video), **UDP 47801** (finding PCs). Windows Firewall asks on first start: allow **Private networks**.
- PCs are found only on the **same network/subnet** while PixShare is open. Guest WiFi or "client isolation" hides them.
- Only the **main monitor** is shared.
- Capture runs only while someone is watching. Otherwise PixShare uses almost no CPU.

## Updates (GitHub Releases)

PixShare updates itself from this repo's **Releases**, and nowhere else.

**To release an update:** change the code, commit, then push a version tag:

```
git tag v1.0.1
git push origin main v1.0.1
```

GitHub Actions (`.github/workflows/release.yml`) builds `PixShare.exe` on GitHub, writes the version into `updater.py`, and publishes the exe plus `PixShare.exe.sha256`.

It also builds **`PixShare-Setup.exe`** (`installer.iss`, Inno Setup): the file to give new people. It installs for the current user, with no admin prompt, into `%LOCALAPPDATA%\Programs\PixShare`, adds Start menu and optional desktop shortcuts, and appears in Apps for uninstalling. Review pictures are kept on uninstall.

When an update is waiting, the PixShare logo gets a red dot and the version in the sidebar gets a red **Update** tag (click it to jump to Install). After the update restarts PixShare, a green "PixShare was updated to vX" notice shows once, and the version keeps a green **Updated** tag until PixShare is closed. Preview both with `ui_preview.py`: `?x#update` and `?x#updated`.

**On each PC:** within 6 hours (or at the next start), PixShare shows **Update available → Install**. It downloads over HTTPS, refuses the file unless its SHA-256 matches, swaps the exe (the old one is kept as `PixShare.old.exe` until the next start) and restarts. Running from source (`python pixshare.py`) never updates itself.

Keep 2FA on the GitHub account: whoever can push a tag here can update every PC.

## Mac version

Every release also has **`PixShare-mac-arm64.dmg`** (Apple Silicon: M1 and later) and **`PixShare-mac-x86_64.dmg`** (Intel Macs), built and tested on GitHub's Macs (`.github/workflows/mac.yml`, `mac_build/`). Push to the `mac` branch to build and test Mac changes without making a release.

**Installing on a Mac:** open the .dmg and drag PixShare into Applications. The app isn't signed with an Apple Developer account, so the first time macOS blocks it:
- macOS 15 and later: **System Settings > Privacy & Security**, scroll down, **Open Anyway**.
- Older macOS: right-click PixShare > **Open** > **Open**.

Then allow, once each: **Local Network** (to find the other PCs), incoming connections in the firewall prompt, and **Screen Recording** the first time someone views the Mac (System Settings > Privacy & Security > Screen Recording, then quit and reopen PixShare). Until Screen Recording is allowed, PixShare shows a red message, because viewers would only see the desktop picture.

**Differences from Windows:**
- **No sound** is shared from a Mac (macOS doesn't let apps record what the speakers play).
- The hide shortcut is **Ctrl+Option+Shift+H** (`mac.py`, a Carbon hot key: no Accessibility permission needed).
- "View screen" opens the other PC in the default browser instead of a PixShare window.
- **Updates:** the red Update mark works, but the button says **Download**: it downloads the new .dmg, and you drag it into Applications. Because the app is unsigned, macOS may ask for Screen Recording again after an update.
- Capture uses `mss` at the display's normal (non-Retina) size; the marks layer and PixShare's own window are kept out of capture with `NSWindowSharingNone`.
