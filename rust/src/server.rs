//! The office-network side: the viewer page, view requests and the WebRTC connection to each viewer.
//! Wire-compatible with the Python PixShare (same routes, JSON fields and status codes), so old and new PCs work
//! together while the office updates.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::{Registry, Slot};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine};
use rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Notify, broadcast, mpsc, watch};
use webrtc::media_stream::Track;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
};

use crate::backend::{Backend, Config, Kind, Viewer, random_hex};
use crate::discovery;
use crate::settings::clean_name;
use crate::video::{DEFAULT_QUALITY, Quality, Video};

const VIEWER_HTML: &str = include_str!("../../viewer.html");
/// Key frames asked for by a viewer (lost packets) are sent at most this often.
const KEYFRAME_GAP: Duration = Duration::from_millis(500);

/// Starts PixShare's network side on its own threads and returns at once. The window (or a test) keeps the
/// returned `Backend` to read the state and answer requests. If the port is taken, the backend still comes back,
/// with the error in its state for the window to show.
/// After an update the old copy may still be closing and holding the port: wait for it a little.
fn bind(host: std::net::IpAddr, port: u16) -> std::io::Result<std::net::TcpListener> {
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match std::net::TcpListener::bind((host, port)) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && std::time::Instant::now() < give_up => {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            other => return other,
        }
    }
}

pub fn start(config: Config) -> anyhow::Result<Backend> {
    let backend = Backend::new(config)?;
    let cfg = backend.config().clone();
    let listener = match bind(cfg.host, cfg.port) {
        Ok(l) => l,
        Err(e) => {
            backend.set_error(format!("Port {} is busy. Is PixShare already open? ({e})", cfg.port));
            return Ok(backend);
        }
    };
    listener.set_nonblocking(true)?;
    backend.set_port(listener.local_addr()?.port());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("pixshare-net")
        .enable_all()
        .build()?;
    backend.set_runtime(runtime.handle().clone());
    let b = backend.clone();
    std::thread::Builder::new()
        .name("pixshare-server".into())
        .spawn(move || {
            runtime.block_on(async move {
                if let Err(e) = serve(b.clone(), listener).await {
                    b.set_error(format!("The network side stopped: {e:#}"));
                }
            })
        })?;
    backend.start_discovery();
    Ok(backend)
}

async fn serve(backend: Backend, listener: std::net::TcpListener) -> anyhow::Result<()> {
    let router = Router::new()
        .route("/view", get(view_page))
        .route("/offer", post(offer))
        .route("/bye", post(bye))
        .route("/status", get(status))
        .route("/settings", post(settings))
        // a 4K picture of marks is bigger than the usual 2 MB limit
        .route(
            "/annotate",
            post(annotate).layer(axum::extract::DefaultBodyLimit::max(
                crate::marks::MAX_BYTES + 64 * 1024,
            )),
        )
        .route("/snapshot", post(snapshot))
        .route("/control", post(control))
        .route("/control/stop", post(control_stop));
    // test builds only: lets automated tests on the same PC read what the owner's window would show
    #[cfg(feature = "test-hooks")]
    let router = router.route("/test/state", get(test_state));
    let router = router
        .layer(axum::middleware::from_fn(crate::guard::guard))
        .with_state(backend.clone());
    let listener = tokio::net::TcpListener::from_std(listener)?;
    tracing::info!("PixShare listening on {}", backend.url());
    axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

async fn view_page(State(b): State<Backend>) -> Html<String> {
    // the owner's name goes inside a <script>: JSON-encoded, with "<" escaped so it can't close the tag
    let owner = serde_json::to_string(&b.name())
        .unwrap_or_default()
        .replace('<', "\\u003c");
    Html(VIEWER_HTML.replace("/*OWNER*/\"\"", &owner))
}

#[derive(Deserialize)]
struct Offer {
    sdp: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
}

fn refused(reason: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": reason }))).into_response()
}

async fn offer(State(b): State<Backend>, ConnectInfo(peer): ConnectInfo<SocketAddr>, body: String) -> Response {
    let Ok(o) = serde_json::from_str::<Offer>(&body) else {
        return (StatusCode::BAD_REQUEST, "bad offer").into_response();
    };
    if o.kind != "offer" {
        return (StatusCode::BAD_REQUEST, "bad offer").into_response();
    }
    let name = clean_name(o.name.as_deref().unwrap_or(""));
    let name = if name.is_empty() { "Someone".to_owned() } else { name };
    let ip = peer.ip().to_canonical();
    // nothing about this screen is sent before the owner says yes
    if let Err(why) = b.ask(&name, ip, Kind::View).await {
        return refused(why.as_str());
    }
    match connect(&b, o.sdp, name, ip).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => {
            tracing::warn!("connection failed: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "connection failed").into_response()
        }
    }
}

struct Events {
    vid: String,
    backend: Backend,
    gathered: mpsc::Sender<()>,
    /// Pictures are sent only after this: packets sent before the encryption is set up are thrown away.
    connected: Arc<Notify>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Events {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if state == RTCPeerConnectionState::Connected {
            self.connected.notify_one();
        }
        if matches!(state, RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed) {
            self.backend.drop_viewer(&self.vid).await;
        }
    }

    /// The viewer page's "control" channel: its mouse and key messages, bound to this viewer's vid.
    async fn on_data_channel(&self, ch: Arc<dyn webrtc::data_channel::DataChannel>) {
        let (b, vid) = (self.backend.clone(), self.vid.clone());
        // everything in a task of its own: the connection waits for this callback before doing anything else
        tokio::spawn(async move {
            if ch.label().await.ok().as_deref() != Some("control") {
                return;
            }
            while let Some(event) = ch.poll().await {
                match event {
                    webrtc::data_channel::DataChannelEvent::OnMessage(m) => {
                        if let Ok(text) = std::str::from_utf8(&m.data) {
                            b.control_input(&vid, text);
                        }
                    }
                    webrtc::data_channel::DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
            b.end_control(Some(&vid)); // channel gone: control ends
        });
    }
}

fn h264() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        // Constrained Baseline: what OpenH264 makes, and what every browser (Safari and iPhone too) decodes
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
        // "nack pli": the browser may ask for a key frame when it loses the picture (handled in keyframe.rs)
        rtcp_feedback: vec![
            RTCPFeedback {
                typ: "nack".into(),
                parameter: "".into(),
            },
            RTCPFeedback {
                typ: "nack".into(),
                parameter: "pli".into(),
            },
            RTCPFeedback {
                typ: "ccm".into(),
                parameter: "fir".into(),
            },
        ],
    }
}

async fn connect(b: &Backend, sdp: String, name: String, ip: IpAddr) -> anyhow::Result<serde_json::Value> {
    let vid = random_hex(8); // also the viewer's secret for /bye, /settings and /status
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: h264(),
            payload_type: 102,
        },
        RtpCodecKind::Video,
    )?;
    media.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: opus(),
            payload_type: 111,
        },
        RtpCodecKind::Audio,
    )?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?
        .with(Slot::from(14_000), crate::keyframe::KeyframeRequests::default());
    let (gathered_tx, mut gathered) = mpsc::channel(1);
    let connected = Arc::new(Notify::new());
    let events = Arc::new(Events {
        vid: vid.clone(),
        backend: b.clone(),
        gathered: gathered_tx,
        connected: connected.clone(),
    });
    let host = b.config().host;
    let mut settings = SettingEngineBuilder::new();
    if host.is_loopback() {
        // development and tests: no mDNS socket on the real network, so Windows Firewall never asks
        settings = settings.with_multicast_dns_mode(MulticastDnsMode::Disabled);
    }
    let udp_ip = if host.is_loopback() { host } else { discovery::lan_ip() };
    let pc = PeerConnectionBuilder::new()
        .with_setting_engine(settings.build())
        .with_configuration(RTCConfigurationBuilder::new().build()) // office network only: no outside STUN servers
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(events)
        .with_runtime(webrtc::runtime::default_runtime().ok_or_else(|| anyhow::anyhow!("no async runtime"))?)
        .with_udp_addrs(vec![format!("{udp_ip}:0")])
        .build()
        .await?;
    let pc: Arc<dyn PeerConnection> = Arc::new(pc);

    let track = Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "pixshare".into(),
            "screen".into(),
            "screen".into(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(rand::random()),
                    ..Default::default()
                },
                codec: h264(),
                ..Default::default()
            }],
        ),
    )?);
    let sender = pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;
    let sound_track = Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "pixshare".into(),
            "sound".into(),
            "sound".into(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(rand::random()),
                    ..Default::default()
                },
                codec: opus(),
                ..Default::default()
            }],
        ),
    )?);
    let sound_sender = pc.add_track(sound_track.clone() as Arc<dyn TrackLocal>).await?;
    pc.set_remote_description(RTCSessionDescription::offer(sdp)?).await?;
    let answer = pc.create_answer(None).await?;
    pc.set_local_description(answer).await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), gathered.recv()).await;
    let local = pc
        .local_description()
        .await
        .ok_or_else(|| anyhow::anyhow!("no answer"))?;
    let payload_type = sender
        .get_parameters()
        .await?
        .rtp_parameters
        .codecs
        .first()
        .map(|c| c.payload_type)
        .ok_or_else(|| anyhow::anyhow!("the viewer doesn't accept H.264"))?;
    let ssrc = *track.ssrcs().await.first().ok_or_else(|| anyhow::anyhow!("no ssrc"))?;
    // a viewer that didn't ask for sound (no audio in its offer) just gets the picture
    let sound_pt = sound_sender
        .get_parameters()
        .await
        .ok()
        .and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type));
    let sound_ssrc = sound_track.ssrcs().await.first().copied();

    let (quality_tx, quality_rx) = watch::channel(DEFAULT_QUALITY);
    b.add_viewer(
        vid.clone(),
        Viewer {
            name,
            ip,
            since: Instant::now(),
            pc,
            quality: quality_tx,
            marks: Default::default(),
            asking_control: false,
        },
    );
    let (video, sound) = (b.video().clone(), b.sound().clone());
    tokio::spawn(async move {
        if tokio::time::timeout(Duration::from_secs(20), connected.notified())
            .await
            .is_ok()
        {
            if let (Some(pt), Some(ssrc)) = (sound_pt, sound_ssrc) {
                tokio::spawn(send_sound(sound, sound_track, ssrc, pt));
            }
            send_pictures(video, track, ssrc, payload_type, quality_rx).await;
        }
    });
    let (w, h) = b.video().screen_size();
    Ok(json!({ "sdp": local.sdp, "type": "answer", "vid": vid, "screen": [w, h] }))
}

/// One viewer's sound, until they leave.
async fn send_sound(sound: crate::sound::Sound, track: Arc<TrackLocalStaticSample>, ssrc: u32, payload_type: u8) {
    let mut pieces = sound.subscribe();
    loop {
        tokio::select! {
            event = track.poll() => if event.is_none() { break }, // connection closed
            piece = pieces.recv() => match piece {
                Ok(data) => {
                    let sample = Sample { data, duration: crate::sound::PIECE_TIME, ..Sample::new(Instant::now()) };
                    if track.sample_writer(ssrc, payload_type).write_sample(&sample).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {} // a little sound lost; carry on
                Err(broadcast::error::RecvError::Closed) => break, // no sound on this PC
            },
        }
    }
}

fn opus() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: crate::sound::RATE,
        channels: 2,
        sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1".to_owned(),
        rtcp_feedback: vec![],
    }
}

/// One viewer's pictures, at the quality they chose, until they leave.
async fn send_pictures(
    video: Video,
    track: Arc<TrackLocalStaticSample>,
    ssrc: u32,
    payload_type: u8,
    mut quality: watch::Receiver<Quality>,
) {
    let mut q = *quality.borrow_and_update();
    let mut pictures = video.subscribe(q);
    let mut last_key = Instant::now();
    loop {
        tokio::select! {
            changed = quality.changed() => {
                if changed.is_err() {
                    break; // the viewer was dropped
                }
                q = *quality.borrow_and_update();
                pictures = video.subscribe(q); // starts with a key frame
            }
            event = track.poll() => match event {
                Some(TrackLocalEvent::OnRtcpPacket(packets)) => {
                    // the browser lost the picture and asks for a whole one
                    if packets.iter().any(|p| crate::keyframe::is_request(p.as_ref())) && last_key.elapsed() >= KEYFRAME_GAP {
                        video.request_keyframe(q);
                        last_key = Instant::now();
                    }
                }
                Some(_) => {}
                None => break, // connection closed
            },
            picture = pictures.recv() => match picture {
                Ok(data) => {
                    let sample = Sample { data, duration: q.frame_duration(), ..Sample::new(Instant::now()) };
                    if track.sample_writer(ssrc, payload_type).write_sample(&sample).await.is_err() {
                        break;
                    }
                }
                // this viewer fell behind and missed pictures: the next ones need a key frame to make sense
                Err(broadcast::error::RecvError::Lagged(_)) => video.request_keyframe(q),
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

#[derive(Deserialize)]
struct VidQuery {
    #[serde(default)]
    vid: String,
}

async fn bye(State(b): State<Backend>, Query(q): Query<VidQuery>) -> &'static str {
    b.drop_viewer(&q.vid).await;
    "ok"
}

async fn status(State(b): State<Backend>, Query(q): Query<VidQuery>) -> Response {
    if !b.is_viewing(&q.vid) {
        return (StatusCode::FORBIDDEN, "not viewing").into_response();
    }
    Json(json!({ "hidden": b.video().hidden(), "control": b.control_state(&q.vid) })).into_response()
}

/// A viewer's marks: `image` (PNG or WebP, see-through) and `comments` (JSON list of `{n, text}`).
/// Only someone the owner allowed, and who is still watching, can draw on this screen.
async fn annotate(State(b): State<Backend>, Query(q): Query<VidQuery>, mut form: axum::extract::Multipart) -> Response {
    if !b.is_viewing(&q.vid) {
        return (StatusCode::FORBIDDEN, "not viewing").into_response();
    }
    let (mut image, mut comments) = (None, Vec::new());
    loop {
        match form.next_field().await {
            Ok(Some(field)) => {
                let name = field.name().unwrap_or("").to_owned();
                let Ok(data) = field.bytes().await else {
                    return (StatusCode::BAD_REQUEST, "bad marks").into_response();
                };
                match name.as_str() {
                    "image" => image = Some(data),
                    "comments" => comments = clean_comments(&data),
                    _ => {}
                }
            }
            Ok(None) => break,
            Err(_) => return (StatusCode::BAD_REQUEST, "bad marks").into_response(),
        }
    }
    let Some(image) = image else {
        return (StatusCode::BAD_REQUEST, "not a PNG or WebP").into_response();
    };
    let screen = b.video().screen_size();
    // decoding a 4K picture takes a while: not on the threads that send the video
    let layer = match tokio::task::spawn_blocking(move || crate::marks::decode(&image, screen)).await {
        Ok(Ok(layer)) => layer,
        _ => return (StatusCode::BAD_REQUEST, "bad marks").into_response(),
    };
    match b.set_marks(&q.vid, layer, comments) {
        Some((hidden, on_video)) => Json(json!({ "hidden": hidden, "onVideo": on_video })).into_response(),
        None => (StatusCode::FORBIDDEN, "not viewing").into_response(), // they left while it decoded
    }
}

/// At most 50 notes of at most 500 characters, numbered, nothing else kept.
fn clean_comments(data: &[u8]) -> Vec<serde_json::Value> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(data).unwrap_or_default();
    list.iter()
        .take(50)
        .filter_map(|c| {
            let n = c["n"].as_i64()?;
            let text: String = c["text"].as_str()?.chars().take(500).collect();
            Some(json!({ "n": n, "text": text }))
        })
        .collect()
}

/// "Send picture": this screen at full resolution with the viewer's marks, saved here for the owner.
async fn snapshot(State(b): State<Backend>, Query(q): Query<VidQuery>) -> Response {
    if !b.is_viewing(&q.vid) {
        return (StatusCode::FORBIDDEN, "not viewing").into_response();
    }
    if b.video().hidden() {
        // the real screen must not leave... or be saved from... a hidden screen
        return (StatusCode::CONFLICT, Json(json!({ "error": "hidden" }))).into_response();
    }
    let me = b.clone();
    match tokio::task::spawn_blocking(move || me.make_review(&q.vid, false)).await {
        Ok(Ok(_)) => {
            b.notify_owner(); // the window comes up with the picture
            Json(json!({ "ok": true })).into_response()
        }
        Ok(Err(e)) => {
            tracing::warn!("couldn't save the picture: {e:#}");
            (StatusCode::SERVICE_UNAVAILABLE, "no picture yet").into_response()
        }
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "no picture yet").into_response(),
    }
}

async fn settings(State(b): State<Backend>, Query(q): Query<HashMap<String, String>>) -> Response {
    // The viewer's secret vid is the key, so one viewer can't change another's stream.
    let num = |k: &str| q.get(k).and_then(|v| v.parse().ok());
    let quality = num("height")
        .zip(num("fps"))
        .and_then(|(h, f)| Quality::new(h as usize, f));
    let vid = q.get("vid").map(String::as_str).unwrap_or("");
    match quality {
        Some(quality) if b.set_quality(vid, quality) => {
            Json(json!({ "height": quality.height, "fps": quality.fps })).into_response()
        }
        _ => (StatusCode::BAD_REQUEST, "bad settings").into_response(),
    }
}

/// "Request control": the owner gets an Allow box. The page then sends mouse and keys on its "control" channel.
async fn control(State(b): State<Backend>, Query(q): Query<VidQuery>) -> Response {
    if !b.is_viewing(&q.vid) {
        return (StatusCode::FORBIDDEN, "not viewing").into_response();
    }
    match b.ask_control(&q.vid).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e @ "unsupported") => (StatusCode::NOT_IMPLEMENTED, Json(json!({ "error": e }))).into_response(),
        Err(e @ ("busy" | "hidden" | "asking")) => (StatusCode::CONFLICT, Json(json!({ "error": e }))).into_response(),
        Err(e) => (StatusCode::FORBIDDEN, Json(json!({ "error": e }))).into_response(),
    }
}

#[cfg(feature = "test-hooks")]
async fn test_state(State(b): State<Backend>, ConnectInfo(peer): ConnectInfo<SocketAddr>) -> Response {
    if !peer.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "this PC only").into_response();
    }
    Json(b.state()).into_response()
}

async fn control_stop(State(b): State<Backend>, Query(q): Query<VidQuery>) -> Json<serde_json::Value> {
    b.end_control(Some(&q.vid));
    Json(json!({ "ok": true }))
}
