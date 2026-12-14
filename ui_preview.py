"""Shows pixshare_ui.html at http://127.0.0.1:47890/ with fake data (no backend). Add #req, #view, #view-marks, #rv, #update, #updated, #hidden or #empty (with ?x before it) for other states."""
import http.server
from pathlib import Path

UI = Path(__file__).with_name("pixshare_ui.html")
MOCK = """<script>
const S = {me: {name: "Lead PC", ip: "192.168.1.17", port: 47800}, error: null, version: location.hash.includes("updated") ? "1.0.1" : "1.0.0",
  updated: location.hash.includes("updated"), hidden: location.hash.includes("hidden"), hotkey: "Ctrl+Alt+Shift+H", controller: location.hash.includes("control") ? "Kasun Perera" : null, firewall: location.hash.includes("fw") ? {rules: !location.hash.includes("norules"), public: location.hash.includes("public")} : null,
  update: /update(?!d)/.test(location.hash) ? {version: "1.0.1", status: null} : null,
  peers: [{id: "a", name: "Nimal Design", ip: "192.168.1.21", port: 47800}, {id: "b", name: "Kasun Perera", ip: "192.168.1.22", port: 47800},
          {id: "c", name: "Ama 3D", ip: "192.168.1.30", port: 47800}, {id: "d", name: "Motion Room PC", ip: "192.168.1.41", port: 47800}],
  requests: location.hash.includes("req") ? [{rid: "r1", name: "Kasun Perera", ip: "192.168.1.22", left: 24, kind: location.hash.includes("askctl") ? "control" : "view"}] : [],
  viewers: location.hash.includes("view") ? [{vid: "v1", name: "Nimal Design", ip: "192.168.1.21", secs: 190, marks: location.hash.includes("marks"), hidden: false,
             comments: location.hash.includes("marks") ? [{n: 1, text: "Logo is too small. Make it 20% bigger."}, {n: 2, text: "Move the price up"}] : []}] : [],
  reviews: location.hash.includes("rv") ? [{fid: "r1", name: "Lead PC", ip: "192.168.1.17", secs: 5, file: "Review 2026-12-09 12-40-00 r1.png",
                                           comments: [{n: 1, text: "Logo is too small. Make it 20% bigger."}, {n: 2, text: "Move the price up"}]}] : []};
// a stand-in "full-quality picture" for the review popup
const FAKE_SHOT = "data:image/svg+xml," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900"><rect width="1600" height="900" fill="#2b2a40"/><rect x="420" y="160" width="760" height="560" rx="20" fill="#f5efe6"/><ellipse cx="800" cy="330" rx="220" ry="110" fill="none" stroke="#f04452" stroke-width="10"/></svg>');
if (location.hash.includes("empty")) S.peers = [];
window.calls = [];
window.pywebview = {api: {
  state: async () => JSON.parse(JSON.stringify(S)),
  answer: async (rid, allow) => { calls.push(["answer", rid, allow]); S.requests = []; },
  stop_viewer: async vid => { calls.push(["stop", vid]); S.viewers = []; },
  rename: async n => { S.me.name = n.trim(); return S.me.name; },
  view: async id => { calls.push(["view", id]); return true; },
  copy_phone_link: async id => "http://x/view",
  copy_my_link: async () => { calls.push(["copy_my_link"]); return "http://192.168.1.17:47800/view"; },
  review_image: async fid => FAKE_SHOT,
  open_review: async fid => { calls.push(["open_review", fid]); },
  save_review: async fid => { calls.push(["save_review", fid]); return "C:/x.png"; },
  install_update: async () => { calls.push(["install_update"]); S.update.status = "downloading"; },
  fix_firewall: async () => { calls.push(["fix_firewall"]); S.firewall = {rules: true, public: false}; return true; },
  stop_control: async () => { calls.push(["stop_control"]); S.controller = null; },
  set_hidden: async h => { calls.push(["set_hidden", h]); S.hidden = h; return h; },
  save_picture: async vid => { calls.push(["save_picture", vid]); const fid = "p" + Date.now();
    S.reviews.unshift({fid, name: "Nimal Design", ip: "192.168.1.21", secs: 0, file: "Review x.png", mine: true, comments: S.viewers[0].comments}); return fid; },
  hide_marks: async (vid, hidden) => { calls.push(["hide_marks", vid, hidden]); S.viewers.forEach(v => v.hidden = hidden); },
}};
setTimeout(() => window.dispatchEvent(new Event("pywebviewready")), 50);
</script>"""


class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = UI.read_text(encoding="utf-8").replace("</body>", MOCK + "</body>").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


http.server.ThreadingHTTPServer(("127.0.0.1", 47890), H).serve_forever()
