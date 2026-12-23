//! The owner's side end to end: a real server on 127.0.0.1 (no firewall rule needed), requests over HTTP, and the
//! owner's answers through the same `Backend` methods the window calls.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pixshare::backend::{Backend, Config};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::Registry;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use webrtc::data_channel::DataChannel;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
};

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn start(ask_secs: f64) -> (Backend, String) {
    let mut c = Config::new(0, LOCAL);
    c.name = Some("Owner </script> PC".into());
    c.test_pattern = true;
    c.ask_timeout = Duration::from_secs_f64(ask_secs);
    c.cooldown = Duration::from_millis(1500);
    // saved pictures go to a folder of the test's own, never the real Pictures folder
    c.reviews_dir =
        Some(std::env::temp_dir().join(format!("pixshare-test-reviews-{}", pixshare::backend::random_hex(4))));
    let b = pixshare::server::start(c).unwrap();
    assert!(b.state()["error"].is_null(), "{}", b.state()["error"]);
    let base = format!("http://127.0.0.1:{}", b.port());
    (b, base)
}

async fn post_offer(base: &str, body: Value) -> (u16, Value) {
    let r = reqwest::Client::new()
        .post(format!("{base}/offer"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn dummy_offer(name: &str) -> Value {
    json!({ "sdp": "v=0", "type": "offer", "name": name })
}

/// Waits until the owner's window would show a request, and returns it.
async fn wait_for_request(b: &Backend) -> Value {
    let start = Instant::now();
    loop {
        if let Some(r) = b.state()["requests"].as_array().and_then(|r| r.first().cloned()) {
            return r;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "no request appeared");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn deny_refuses_and_then_asks_them_to_wait() {
    let (b, base) = start(10.0);
    let asking = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, dummy_offer("  Nimal \n Perera ")).await }
    });
    let r = wait_for_request(&b).await;
    assert_eq!(r["name"], "Nimal Perera", "names are cleaned to one line");
    assert_eq!(r["kind"], "view");
    assert_eq!(r["ip"], "127.0.0.1");
    assert!(r["pc"].is_null(), "no PixShare PC announces from this address");
    assert!(r["left"].as_u64().unwrap() <= 10);
    b.answer(r["rid"].as_str().unwrap(), false);
    assert_eq!(asking.await.unwrap(), (403, json!({ "error": "denied" })));
    assert!(b.state()["requests"].as_array().unwrap().is_empty());

    // straight after a No, the same address must wait (no box appears)
    assert_eq!(
        post_offer(&base, dummy_offer("again")).await,
        (403, json!({ "error": "wait" }))
    );
    assert!(b.state()["requests"].as_array().unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(1700)).await;
    let again = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, dummy_offer("later")).await }
    });
    let r = wait_for_request(&b).await;
    assert_eq!(r["name"], "later", "after the pause they may ask again");
    b.answer(r["rid"].as_str().unwrap(), false);
    assert_eq!(again.await.unwrap().0, 403);
}

#[tokio::test]
async fn one_request_per_address_at_a_time() {
    let (b, base) = start(10.0);
    let first = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, dummy_offer("first")).await }
    });
    let r = wait_for_request(&b).await;
    assert_eq!(
        post_offer(&base, dummy_offer("second")).await,
        (403, json!({ "error": "wait" }))
    );
    assert_eq!(
        b.state()["requests"].as_array().unwrap().len(),
        1,
        "only one box on screen"
    );
    b.answer(r["rid"].as_str().unwrap(), false);
    assert_eq!(first.await.unwrap().0, 403);
}

#[tokio::test]
async fn no_answer_is_a_no() {
    let (b, base) = start(0.8);
    assert_eq!(
        post_offer(&base, dummy_offer("x")).await,
        (403, json!({ "error": "timeout" }))
    );
    assert!(b.state()["requests"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn giving_up_takes_the_box_away_without_a_pause() {
    let (b, base) = start(10.0);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
        .unwrap();
    let gave_up = client
        .post(format!("{base}/offer"))
        .json(&dummy_offer("impatient"))
        .send()
        .await;
    assert!(gave_up.is_err(), "the client gave up");
    let start = Instant::now();
    while !b.state()["requests"].as_array().unwrap().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "the box stayed after the asker left"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // giving up is not a No: they can ask again at once
    let again = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, dummy_offer("again")).await }
    });
    let r = wait_for_request(&b).await;
    b.answer(r["rid"].as_str().unwrap(), false);
    assert_eq!(again.await.unwrap(), (403, json!({ "error": "denied" })));
}

#[tokio::test]
async fn other_websites_are_refused_and_pages_are_locked_down() {
    let (b, base) = start(10.0);
    let http = reqwest::Client::new();
    let r = http
        .post(format!("{base}/offer"))
        .header("Origin", "http://evil.example")
        .json(&dummy_offer("x"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    assert_eq!(r.text().await.unwrap(), "wrong origin");
    assert!(
        b.state()["requests"].as_array().unwrap().is_empty(),
        "no box for a forged request"
    );

    let page = http.get(format!("{base}/view")).send().await.unwrap();
    for (h, v) in [
        ("x-frame-options", "DENY"),
        ("x-content-type-options", "nosniff"),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", "frame-ancestors 'none'"),
    ] {
        assert_eq!(page.headers()[h], v, "{h}");
    }
    let html = page.text().await.unwrap();
    assert!(
        html.contains(r#"const OWNER = "Owner \u003c/script> PC";"#),
        "owner name is escaped inside <script>"
    );
    assert!(!html.contains("Owner </script> PC"));

    assert_eq!(post_offer(&base, json!({ "nonsense": 1 })).await.0, 400);
    assert_eq!(post_offer(&base, json!({ "sdp": "x", "type": "answer" })).await.0, 400);
    for path in ["/status?vid=nobody", "/status"] {
        assert_eq!(
            http.get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );
    }
    let s = http
        .post(format!("{base}/settings?vid=nobody&height=1080&fps=30"))
        .send()
        .await
        .unwrap();
    assert_eq!(s.status().as_u16(), 400, "a stranger can't change anyone's stream");
}

struct Client(mpsc::Sender<()>, mpsc::Sender<RTCPeerConnectionState>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Client {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.0.try_send(());
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.1.try_send(state);
    }
}

/// A WebRTC viewer, like the browser's: receive-only video.
/// A viewer like the page: a picture to receive and a "control" channel made before the offer.
async fn viewer() -> (
    Arc<dyn PeerConnection>,
    String,
    mpsc::Receiver<RTCPeerConnectionState>,
    Arc<dyn DataChannel>,
) {
    let mut media = MediaEngine::default();
    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.into(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(),
        rtcp_feedback: vec![],
    };
    media
        .register_codec(
            RTCRtpCodecParameters {
                rtp_codec: codec,
                payload_type: 102,
            },
            RtpCodecKind::Video,
        )
        .unwrap();
    let registry = register_default_interceptors(Registry::new(), &mut media).unwrap();
    let (gathered_tx, mut gathered) = mpsc::channel(1);
    let (state_tx, state) = mpsc::channel(16);
    let pc = PeerConnectionBuilder::new()
        .with_setting_engine(
            SettingEngineBuilder::new()
                .with_multicast_dns_mode(MulticastDnsMode::Disabled)
                .build(),
        )
        .with_configuration(RTCConfigurationBuilder::new().build())
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(Client(gathered_tx, state_tx)))
        .with_runtime(webrtc::runtime::default_runtime().unwrap())
        .with_udp_addrs(vec!["127.0.0.1:0"])
        .build()
        .await
        .unwrap();
    let pc: Arc<dyn PeerConnection> = Arc::new(pc);
    let init = RTCRtpTransceiverInit {
        direction: RTCRtpTransceiverDirection::Recvonly,
        ..Default::default()
    };
    pc.add_transceiver_from_kind(RtpCodecKind::Video, Some(init))
        .await
        .unwrap();
    let control = pc.create_data_channel("control", None).await.unwrap();
    let offer = pc.create_offer(None).await.unwrap();
    pc.set_local_description(offer).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), gathered.recv())
        .await
        .unwrap();
    let sdp = pc.local_description().await.unwrap().sdp;
    (pc, sdp, state, control)
}

#[tokio::test]
async fn an_allowed_viewer_watches_changes_quality_and_leaves() {
    let (b, base) = start(10.0);
    let (pc, sdp, mut states, _) = viewer().await;
    let asking = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, json!({ "sdp": sdp, "type": "offer", "name": "Kamal" })).await }
    });
    let r = wait_for_request(&b).await;
    b.answer(r["rid"].as_str().unwrap(), true);
    let (status, answer) = asking.await.unwrap();
    assert_eq!(status, 200, "{answer}");
    let vid = answer["vid"].as_str().unwrap().to_owned();
    assert_eq!(vid.len(), 16);
    assert_eq!(answer["type"], "answer");
    pc.set_remote_description(RTCSessionDescription::answer(answer["sdp"].as_str().unwrap().into()).unwrap())
        .await
        .unwrap();
    let connected = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(s) = states.recv().await {
            if s == RTCPeerConnectionState::Connected {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(connected, Ok(true), "the viewer connected");

    let viewers = b.state()["viewers"].clone();
    assert_eq!(viewers.as_array().unwrap().len(), 1);
    assert_eq!(viewers[0]["name"], "Kamal");
    assert_eq!(viewers[0]["vid"], vid.as_str());

    let http = reqwest::Client::new();
    let get = |path: String| http.get(format!("{base}{path}")).send();
    let st: Value = get(format!("/status?vid={vid}")).await.unwrap().json().await.unwrap();
    assert_eq!(st, json!({ "hidden": false, "control": "off" }));
    b.set_hidden(true);
    let st: Value = get(format!("/status?vid={vid}")).await.unwrap().json().await.unwrap();
    assert_eq!(st["hidden"], true, "the viewer page learns the screen is hidden");
    b.set_hidden(false);

    let post = |path: String| http.post(format!("{base}{path}")).send();
    let ok = post(format!("/settings?vid={vid}&height=720&fps=15")).await.unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(ok.json::<Value>().await.unwrap(), json!({ "height": 720, "fps": 15 }));
    for bad in ["height=721&fps=15", "height=720&fps=1000", "height=x&fps=15", "fps=15"] {
        let r = post(format!("/settings?vid={vid}&{bad}")).await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "{bad}");
    }

    assert_eq!(post(format!("/bye?vid={vid}")).await.unwrap().status().as_u16(), 200);
    assert!(b.state()["viewers"].as_array().unwrap().is_empty());
    assert_eq!(get(format!("/status?vid={vid}")).await.unwrap().status().as_u16(), 403);
    pc.close().await.unwrap();
}

#[tokio::test]
async fn the_owner_can_stop_a_viewer() {
    let (b, base) = start(10.0);
    let (_pc, sdp, _states, _) = viewer().await;
    let asking = tokio::spawn({
        let base = base.clone();
        async move { post_offer(&base, json!({ "sdp": sdp, "type": "offer", "name": "Ruwan" })).await }
    });
    let r = wait_for_request(&b).await;
    b.answer(r["rid"].as_str().unwrap(), true);
    let (_, answer) = asking.await.unwrap();
    let vid = answer["vid"].as_str().unwrap();
    b.stop_viewer(vid);
    let start = Instant::now();
    while b.is_viewing(vid) {
        assert!(start.elapsed() < Duration::from_secs(3), "the viewer wasn't stopped");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A viewer the owner allowed, connected: (their connection, their vid).
async fn allowed_viewer(
    b: &Backend,
    base: &str,
    name: &str,
) -> (Arc<dyn PeerConnection>, String, Arc<dyn DataChannel>) {
    let (pc, sdp, mut states, control) = viewer().await;
    let asking = tokio::spawn({
        let (base, name) = (base.to_owned(), name.to_owned());
        async move { post_offer(&base, json!({ "sdp": sdp, "type": "offer", "name": name })).await }
    });
    let r = wait_for_request(b).await;
    b.answer(r["rid"].as_str().unwrap(), true);
    let (status, answer) = asking.await.unwrap();
    assert_eq!(status, 200, "{answer}");
    pc.set_remote_description(RTCSessionDescription::answer(answer["sdp"].as_str().unwrap().into()).unwrap())
        .await
        .unwrap();
    let connected = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(s) = states.recv().await {
            if s == RTCPeerConnectionState::Connected {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(connected, Ok(true), "the viewer connected");
    (pc, answer["vid"].as_str().unwrap().to_owned(), control)
}

fn marks_png(w: u32, h: u32) -> Vec<u8> {
    // a red square in the top-left corner, see-through elsewhere
    let img = image::RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba(if x < w / 4 && y < h / 4 {
            [255, 0, 0, 255]
        } else {
            [0; 4]
        })
    });
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

async fn post_marks(base: &str, vid: &str, png: Vec<u8>, comments: &str) -> reqwest::Response {
    let form = reqwest::multipart::Form::new()
        .part("image", reqwest::multipart::Part::bytes(png).file_name("marks.png"))
        .text("comments", comments.to_owned());
    reqwest::Client::new()
        .post(format!("{base}/annotate?vid={vid}"))
        .multipart(form)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_viewer_draws_and_sends_a_picture() {
    let (b, base) = start(10.0);
    let (stranger, _) = (post_marks(&base, "nobody", marks_png(8, 8), "[]").await, ());
    assert_eq!(stranger.status().as_u16(), 403, "only someone allowed can draw");

    let (pc, vid, _) = allowed_viewer(&b, &base, "Nimali").await;
    let notes = r#"[{"n": 1, "text": "make this blue"}, {"n": 2, "text": "move it left"}, {"bad": true}]"#;
    let r = post_marks(&base, &vid, marks_png(960, 540), notes).await; // drawn on a smaller screen: scaled up
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({ "hidden": false, "onVideo": false })
    );
    let v = &b.state()["viewers"][0];
    assert_eq!(v["marks"], true);
    assert_eq!(
        v["comments"],
        json!([{ "n": 1, "text": "make this blue" }, { "n": 2, "text": "move it left" }])
    );

    for bad in [b"GIF89a, not allowed".to_vec(), b"\x89PNG\r\n\x1a\n cut short".to_vec()] {
        assert_eq!(post_marks(&base, &vid, bad, "[]").await.status().as_u16(), 400);
    }
    b.hide_marks(&vid, true);
    assert_eq!(
        b.state()["viewers"][0]["hidden"],
        true,
        "the owner turned their marks off"
    );
    b.hide_marks(&vid, false);

    let http = reqwest::Client::new();
    let snap = http.post(format!("{base}/snapshot?vid={vid}")).send().await.unwrap();
    assert_eq!(snap.status().as_u16(), 200);
    let review = b.state()["reviews"][0].clone();
    assert_eq!(
        (review["name"].as_str(), review["mine"].as_bool()),
        (Some("Nimali"), Some(false))
    );
    let path = b
        .review_path(review["fid"].as_str().unwrap())
        .expect("the picture is saved");
    assert!(
        !path.file_name().unwrap().to_string_lossy().contains("Nimali"),
        "never the viewer's name in a file name"
    );
    let img = image::open(&path).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (1920, 1080), "full resolution, not the video");
    assert_eq!(img.get_pixel(10, 10).0, [255, 0, 0], "with their marks on top");
    let notes = std::fs::read_to_string(path.with_extension("txt")).unwrap();
    assert!(notes.contains("Nimali") && notes.contains("1. make this blue") && notes.contains("2. move it left"));

    let mine = b.make_review(&vid, true).unwrap();
    assert_eq!(b.state()["reviews"][0]["fid"], mine.as_str(), "newest first");
    assert_eq!(b.state()["reviews"][0]["mine"], true);

    b.set_hidden(true);
    let hidden = http.post(format!("{base}/snapshot?vid={vid}")).send().await.unwrap();
    assert_eq!(
        hidden.status().as_u16(),
        409,
        "a hidden screen can't be saved by a viewer"
    );
    b.set_hidden(false);

    assert_eq!(
        http.post(format!("{base}/bye?vid={vid}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        post_marks(&base, &vid, marks_png(8, 8), "[]").await.status().as_u16(),
        403,
        "gone: no more drawing"
    );
    pc.close().await.unwrap();
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[cfg(windows)]
async fn send_when_open(ch: &Arc<dyn DataChannel>, text: &str) {
    for _ in 0..100 {
        if ch.ready_state().await.ok() == Some(webrtc::data_channel::RTCDataChannelState::Open) {
            ch.send_text(text).await.unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the control channel never opened");
}

#[cfg(windows)]
/// Waits until `f` holds (input arrives over the network, a moment later).
async fn eventually(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}");
}

#[cfg(windows)]
#[tokio::test]
async fn a_viewer_controls_only_after_allow_and_the_owner_takes_it_back() {
    use pixshare::control::Input;
    let (b, base) = start(10.0);
    let (pc, vid, ch) = allowed_viewer(&b, &base, "Ruwan").await;
    let http = reqwest::Client::new();
    let control_status = || async {
        let st: Value = http
            .get(format!("{base}/status?vid={vid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        st["control"].clone()
    };
    let ask = || {
        let (http, url) = (http.clone(), format!("{base}/control?vid={vid}"));
        tokio::spawn(async move { http.post(url).send().await.unwrap().status().as_u16() })
    };

    // before Allow: nothing happens
    send_when_open(&ch, r#"{"t":"m","x":0.5,"y":0.5}"#).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(b.test_inputs().is_empty(), "no input before the owner allows control");

    // a page that gives up waiting takes its box away and can ask again
    let gave_up = ask();
    wait_for_request(&b).await;
    gave_up.abort();
    eventually("the box goes away", || {
        b.state()["requests"].as_array().unwrap().is_empty()
    })
    .await;
    assert_eq!(control_status().await, "off");

    let asking = ask();
    let r = wait_for_request(&b).await;
    assert_eq!(r["kind"], "control");
    assert_eq!(control_status().await, "asking");
    b.answer(r["rid"].as_str().unwrap(), true);
    assert_eq!(asking.await.unwrap(), 200);
    assert_eq!(b.state()["controller"], "Ruwan");
    assert_eq!(control_status().await, "on");

    send_when_open(&ch, r#"{"t":"m","x":0.5,"y":2}"#).await;
    send_when_open(&ch, r#"{"t":"k","c":"KeyA","d":true}"#).await;
    send_when_open(&ch, r#"{"t":"k","c":"Launch","d":true}"#).await; // not a key we allow
    eventually("the mouse and key arrive", || b.test_inputs().len() >= 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.test_inputs(), [Input::Move(32768, 65535), Input::Key(0x1E, false)]);

    let stranger = http.post(format!("{base}/control?vid=nobody")).send().await.unwrap();
    assert_eq!(stranger.status().as_u16(), 403, "only a viewer can ask");

    // hiding the screen takes control back and lets go of the held key
    b.set_hidden(true);
    assert!(b.state()["controller"].is_null());
    assert_eq!(
        b.test_inputs().last(),
        Some(&Input::Key(0x1E, true)),
        "the held key is let go"
    );
    send_when_open(&ch, r#"{"t":"m","x":0.1,"y":0.1}"#).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.test_inputs().len(), 3, "no input after control ends");
    assert_eq!(ask().await.unwrap(), 409, "no control of a hidden screen");
    b.set_hidden(false);

    // allowed again, then the owner's Stop button
    let asking = ask();
    let r = wait_for_request(&b).await;
    b.answer(r["rid"].as_str().unwrap(), true);
    assert_eq!(asking.await.unwrap(), 200);
    b.stop_control();
    assert!(b.state()["controller"].is_null(), "the owner's Stop button");
    assert_eq!(control_status().await, "off");

    // allowed again, then the viewer leaves: control ends with them
    let asking = ask();
    let r = wait_for_request(&b).await;
    b.answer(r["rid"].as_str().unwrap(), true);
    assert_eq!(asking.await.unwrap(), 200);
    http.post(format!("{base}/bye?vid={vid}")).send().await.unwrap();
    assert!(b.state()["controller"].is_null(), "control leaves with the viewer");
    pc.close().await.unwrap();
}
