//! The LAN side: the viewer page and the WebRTC handshake, wire-compatible with the Python PixShare
//! (same routes, JSON fields and status codes), so old and new PCs work together during the rollout.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use rtc::ice::mdns::MulticastDnsMode;
use rtc::interceptor::{Registry, Slot};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, Notify, mpsc};
use webrtc::media_stream::Track;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
};

use crate::Args;
use crate::video::Video;

const VIEWER_HTML: &str = include_str!("../../viewer.html");

struct Viewer {
    name: String,
    pc: Arc<dyn PeerConnection>,
}

struct App {
    args: Args,
    owner: String,
    video: Video,
    viewers: Mutex<HashMap<String, Viewer>>,
}

pub async fn serve(args: Args, video: Video) -> anyhow::Result<()> {
    let owner = args.name.clone().unwrap_or_else(|| "PixShare".into());
    let addr = SocketAddr::new(args.host, args.port);
    let app = Arc::new(App {
        args,
        owner,
        video,
        viewers: Mutex::default(),
    });
    let router = Router::new()
        .route("/view", get(view_page))
        .route("/offer", post(offer))
        .route("/bye", post(bye))
        .route("/status", get(status))
        .route("/settings", post(settings))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("PixShare listening on http://{addr}/view");
    axum::serve(listener, router).await?;
    Ok(())
}

async fn view_page(State(app): State<Arc<App>>) -> Html<String> {
    // the owner's name goes inside a <script>: JSON-encoded, with "<" escaped so it can't close the tag
    let owner = serde_json::to_string(&app.owner)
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
    name: String,
}

fn error(status: StatusCode, reason: &str) -> Response {
    (status, Json(json!({ "error": reason }))).into_response()
}

async fn offer(State(app): State<Arc<App>>, body: String) -> Response {
    let Ok(o) = serde_json::from_str::<Offer>(&body) else {
        return (StatusCode::BAD_REQUEST, "bad offer").into_response();
    };
    if o.kind != "offer" {
        return (StatusCode::BAD_REQUEST, "bad offer").into_response();
    }
    if !auto_allow(&app.args) {
        return error(StatusCode::FORBIDDEN, "denied"); // the Allow box comes in the next milestone
    }
    let name = clean_name(&o.name);
    match connect(&app, o.sdp, name).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => {
            tracing::warn!("connection failed: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "connection failed").into_response()
        }
    }
}

#[cfg(feature = "test-hooks")]
fn auto_allow(args: &Args) -> bool {
    args.auto_allow
}

#[cfg(not(feature = "test-hooks"))]
fn auto_allow(_: &Args) -> bool {
    false
}

/// Names come from the network: one short line only (same rule as the Python version).
pub fn clean_name(value: &str) -> String {
    let joined = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = joined.chars().take(40).collect();
    if name.is_empty() { "Someone".into() } else { name }
}

struct Events {
    vid: String,
    app: Arc<App>,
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
            drop_viewer(&self.app, &self.vid).await;
        }
    }
}

async fn connect(app: &Arc<App>, sdp: String, name: String) -> anyhow::Result<serde_json::Value> {
    let vid = random_hex(8);
    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        // Constrained Baseline: what openh264 makes, and what every browser (Safari and iPhone too) decodes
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
    };
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: codec.clone(),
            payload_type: 102,
        },
        RtpCodecKind::Video,
    )?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?
        .with(Slot::from(14_000), crate::keyframe::KeyframeRequests::default());
    let (gathered_tx, mut gathered) = mpsc::channel(1);
    let connected = Arc::new(Notify::new());
    let events = Arc::new(Events {
        vid: vid.clone(),
        app: app.clone(),
        gathered: gathered_tx,
        connected: connected.clone(),
    });
    let mut settings = SettingEngineBuilder::new();
    if app.args.host.is_loopback() {
        // development and tests: no mDNS socket on the real network, so Windows Firewall never asks
        settings = settings.with_multicast_dns_mode(MulticastDnsMode::Disabled);
    }
    let pc = PeerConnectionBuilder::new()
        .with_setting_engine(settings.build())
        .with_configuration(RTCConfigurationBuilder::new().build()) // LAN only: no outside STUN servers
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(events)
        .with_runtime(webrtc::runtime::default_runtime().ok_or_else(|| anyhow::anyhow!("no async runtime"))?)
        .with_udp_addrs(vec![format!("{}:0", udp_ip(app.args.host))])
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
                codec,
                ..Default::default()
            }],
        ),
    )?);
    let sender = pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;

    pc.set_remote_description(RTCSessionDescription::offer(sdp)?).await?;
    let answer = pc.create_answer(None).await?;
    pc.set_local_description(answer).await?;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), gathered.recv()).await;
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
    let video = app.video.clone();
    let duration = video.frame_duration();
    let requests = track.clone();
    let asker = video.clone();
    tokio::spawn(async move {
        // the browser asks again for a key frame when it loses the picture
        while let Some(event) = requests.poll().await {
            let TrackLocalEvent::OnRtcpPacket(packets) = event else {
                continue;
            };
            if packets.iter().any(|p| crate::keyframe::is_request(p.as_ref())) {
                asker.request_keyframe();
            }
        }
    });
    tokio::spawn(async move {
        if tokio::time::timeout(std::time::Duration::from_secs(20), connected.notified())
            .await
            .is_err()
        {
            return; // never connected
        }
        let mut pictures = video.subscribe();
        loop {
            match pictures.recv().await {
                Ok(data) => {
                    let sample = Sample {
                        data,
                        duration,
                        ..Sample::new(Instant::now())
                    };
                    if track
                        .sample_writer(ssrc, payload_type)
                        .write_sample(&sample)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });

    app.viewers.lock().await.insert(vid.clone(), Viewer { name, pc });
    let (w, h) = *app.video.screen.lock().unwrap();
    Ok(json!({ "sdp": local.sdp, "type": "answer", "vid": vid, "screen": [w, h] }))
}

/// The address WebRTC video goes out on: the office network address, or loopback in development.
fn udp_ip(host: IpAddr) -> IpAddr {
    if host.is_loopback() {
        host
    } else {
        lan_ip().unwrap_or(host)
    }
}

/// This PC's address on the office network: the one the default route uses (no packet is sent).
pub fn lan_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("10.255.255.255:1").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

#[derive(Deserialize)]
struct VidQuery {
    #[serde(default)]
    vid: String,
}

async fn drop_viewer(app: &App, vid: &str) {
    let v = app.viewers.lock().await.remove(vid);
    if let Some(v) = v {
        tracing::info!("{} stopped viewing", v.name);
        let _ = v.pc.close().await;
    }
}

async fn bye(State(app): State<Arc<App>>, Query(q): Query<VidQuery>) -> &'static str {
    drop_viewer(&app, &q.vid).await;
    "ok"
}

async fn status(State(app): State<Arc<App>>, Query(q): Query<VidQuery>) -> Response {
    if !app.viewers.lock().await.contains_key(&q.vid) {
        return (StatusCode::FORBIDDEN, "not viewing").into_response();
    }
    Json(json!({ "hidden": false, "control": "off" })).into_response()
}

async fn settings(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    // quality and fps per viewer arrive with the core milestone; accept and echo for now
    let vid = q.get("vid").cloned().unwrap_or_default();
    if !app.viewers.lock().await.contains_key(&vid) {
        return (StatusCode::BAD_REQUEST, "bad settings").into_response();
    }
    let height: u32 = q.get("height").and_then(|v| v.parse().ok()).unwrap_or(1080);
    let fps: u32 = q.get("fps").and_then(|v| v.parse().ok()).unwrap_or(30);
    Json(json!({ "height": height, "fps": fps })).into_response()
}

fn random_hex(bytes: usize) -> String {
    (0..bytes).map(|_| format!("{:02x}", rand::random::<u8>())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_short_line() {
        assert_eq!(clean_name("  Nimal \n\t Perera "), "Nimal Perera");
        assert_eq!(clean_name(""), "Someone");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), 40);
    }
}
