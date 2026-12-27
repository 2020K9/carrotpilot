//! Carrot Vision 3D (`com.carrotvision3d.cv4`) compatibility endpoints.
//!
//! The Android app loads `/js/realtime/vision_compact.js` and opens
//! `/ws/compact_state?services=a,b,c`. The legacy web serves the decoder from
//! `carrot/web/js/realtime/vision_compact.js` and relays CVS1 frames batched as
//! CVB1, encoded by `carrot/realtime/compact_state.py` (shared Rust encoder
//! `rust/crates/carrot-state`). These routes reproduce that wire contract in
//! the native server.
use super::{ErrorCode, RequestId, failure};
use axum::{
    Extension,
    extract::{
        RawQuery,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::SinkExt;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};

pub(super) const VISION_COMPACT_JS: &str = "/js/realtime/vision_compact.js";
pub(super) const COMPACT_STATE: &str = "/ws/compact_state";

/// The decoder script the legacy web serves at the same path. Embedded so the
/// packaged server does not depend on a checkout path at runtime.
const DECODER: &str = include_str!("../../../../../web/js/realtime/vision_compact.js");

const SMALL_QUEUE: usize = 250 * 1024;
const MEDIUM_QUEUE: usize = 2 * 1024 * 1024;
const BIG_QUEUE: usize = 10 * 1024 * 1024;

/// Every service in `compact_state.py`: name, display interval in ms
/// (`COMPACT_SERVICE_INTERVALS`, default 50 ms) and msgq queue size
/// (`openpilot/cereal/services.py`).
const SERVICES: [(&str, u64, usize); 21] = [
    ("carState", 16, SMALL_QUEUE),
    ("controlsState", 30, MEDIUM_QUEUE),
    ("deviceState", 500, SMALL_QUEUE),
    ("peripheralState", 500, SMALL_QUEUE),
    ("carrotMan", 100, SMALL_QUEUE),
    ("selfdriveState", 200, SMALL_QUEUE),
    ("gpsLocationExternal", 500, SMALL_QUEUE),
    ("longitudinalPlan", 50, SMALL_QUEUE),
    ("modelV2", 50, BIG_QUEUE),
    ("liveCalibration", 250, SMALL_QUEUE),
    ("roadCameraState", 250, SMALL_QUEUE),
    ("lateralPlan", 50, SMALL_QUEUE),
    ("radarState", 50, SMALL_QUEUE),
    ("carControl", 30, SMALL_QUEUE),
    ("liveDelay", 250, SMALL_QUEUE),
    ("liveTorqueParameters", 250, SMALL_QUEUE),
    ("liveParameters", 250, SMALL_QUEUE),
    ("liveTracks", 100, SMALL_QUEUE),
    ("cameraOdometry", 50, SMALL_QUEUE),
    ("carrotNavi", 500, SMALL_QUEUE),
    ("livePose", 50, SMALL_QUEUE),
];

const BATCH_MAGIC: &[u8; 4] = b"CVB1";
/// Same coalescing window as the legacy hub's compact sender.
const BATCH_WINDOW: Duration = Duration::from_millis(6);
const WRITE_LIMIT: Duration = Duration::from_millis(750);
const MAX_MESSAGE: usize = 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(target_os = "linux")]
const IDLE_CLOSE: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
const RETRY: Duration = Duration::from_millis(30);
#[cfg(target_os = "linux")]
const POLL_MIN: Duration = Duration::from_millis(2);
#[cfg(target_os = "linux")]
const POLL_MAX: Duration = Duration::from_millis(30);

fn spec(name: &str) -> Option<(&'static str, u64, usize)> {
    SERVICES
        .iter()
        .find(|(service, ..)| *service == name)
        .copied()
}

fn strip_service(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Parses and validates `?services=...` like the legacy aiohttp handler:
/// missing or empty list is 400, an unknown service is 404.
fn requested_services(raw: Option<&str>) -> Result<Vec<&'static str>, (StatusCode, ErrorCode)> {
    let Some(query) = raw.and_then(|raw| super::compat::query_param(raw, "services")) else {
        return Err((StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest));
    };
    let mut services: Vec<&'static str> = Vec::new();
    for name in query.split(',').map(strip_service).filter(|name| !name.is_empty()) {
        let Some((service, ..)) = spec(name) else {
            return Err((StatusCode::NOT_FOUND, ErrorCode::NotFound));
        };
        if !services.contains(&service) {
            services.push(service);
        }
    }
    if services.is_empty() {
        return Err((StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest));
    }
    Ok(services)
}

/// `GET /js/realtime/vision_compact.js` — the decoder script the cv4 app loads.
pub(super) async fn vision_compact_js() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        DECODER,
    )
        .into_response()
}

#[derive(serde::Serialize)]
struct Hello {
    mode: &'static str,
    services: Vec<&'static str>,
}

/// `WS /ws/compact_state?services=...` — JSON hello, then binary CVB1 batches
/// of CVS1 frames.
pub(super) async fn compact_state(
    Extension(id): Extension<RequestId>,
    Extension(hub): Extension<CompactHub>,
    RawQuery(raw): RawQuery,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let services = match requested_services(raw.as_deref()) {
        Ok(services) => services,
        Err((status, code)) => return failure(id, status, code),
    };
    let Ok(ws) = ws else {
        return failure(id, StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest);
    };
    let hello = serde_json::to_string(&Hello {
        mode: "carrot-state-v1",
        services: services.clone(),
    })
    .unwrap_or_else(|_| "{\"mode\":\"carrot-state-v1\",\"services\":[]}".into());
    let (handle, queue) = hub.register(&services);
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_MESSAGE + 1024)
        .on_upgrade(move |socket| async move {
            let _ = serve(socket, hello, queue, handle).await;
        })
        .into_response()
}

#[derive(Default)]
struct ClientQueue {
    pending: Mutex<BTreeMap<&'static str, Vec<u8>>>,
    ready: Notify,
}

impl ClientQueue {
    #[cfg(target_os = "linux")]
    fn push(&self, service: &'static str, frame: Vec<u8>) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(service, frame);
        self.ready.notify_one();
    }

    /// Resolves once at least one frame was moved into `into`. Cancel-safe.
    async fn take(&self, into: &mut BTreeMap<&'static str, Vec<u8>>) {
        loop {
            let notified = self.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                if !pending.is_empty() {
                    into.append(&mut pending);
                    return;
                }
            }
            notified.await;
        }
    }
}

/// Shared handle to the compact-state relay. Nothing is opened until the first
/// WebSocket client registers.
#[derive(Clone)]
pub struct CompactHub {
    inner: Arc<Inner>,
}

struct Inner {
    #[cfg(target_os = "linux")]
    command: Mutex<Option<std::sync::mpsc::Sender<owner::Command>>>,
    next: AtomicU64,
}

impl Default for CompactHub {
    fn default() -> Self {
        Self::new()
    }
}

impl CompactHub {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                #[cfg(target_os = "linux")]
                command: Mutex::new(None),
                next: AtomicU64::new(1),
            }),
        }
    }

    fn register(&self, services: &[&'static str]) -> (ClientHandle, Arc<ClientQueue>) {
        let queue = Arc::new(ClientQueue::default());
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        self.inner.send(owner::Command::Register {
            id,
            services: services.to_vec(),
            queue: Arc::clone(&queue),
        });
        #[cfg(not(target_os = "linux"))]
        let _ = services;
        (ClientHandle { hub: self.clone(), id }, queue)
    }

    fn unregister(&self, id: u64) {
        #[cfg(target_os = "linux")]
        self.inner.send(owner::Command::Unregister(id));
        #[cfg(not(target_os = "linux"))]
        let _ = id;
    }
}

struct ClientHandle {
    hub: CompactHub,
    id: u64,
}

impl Drop for ClientHandle {
    fn drop(&mut self) {
        self.hub.unregister(self.id);
    }
}

#[cfg(target_os = "linux")]
impl Inner {
    fn send(&self, command: owner::Command) {
        let mut guard = self.command.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let (sender, receiver) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("compact-state".into())
                .spawn(move || owner::run(receiver));
            if spawned.is_err() {
                return;
            }
            *guard = Some(sender);
        }
        if let Some(sender) = guard.as_ref() {
            let _ = sender.send(command);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let guard = self.command.get_mut().unwrap_or_else(|e| e.into_inner());
            if let Some(sender) = guard.take() {
                let _ = sender.send(owner::Command::Shutdown);
            }
        }
    }
}

async fn flush_at(window: Option<Instant>) {
    match window {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn write<S: futures_util::Sink<Message> + Unpin>(sink: &mut S, message: Message) -> Result<(), ()> {
    match tokio::time::timeout(WRITE_LIMIT, SinkExt::send(sink, message)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

/// CVB1: magic, u16 frame count, then per frame u32 length + CVS1 frame.
fn batch<'a>(frames: impl Iterator<Item = &'a Vec<u8>>) -> Vec<u8> {
    let frames: Vec<&'a [u8]> = frames.map(Vec::as_slice).collect();
    let mut out = Vec::new();
    out.extend_from_slice(BATCH_MAGIC);
    out.extend(u16::try_from(frames.len()).unwrap_or(0).to_le_bytes());
    for frame in frames {
        out.extend(u32::try_from(frame.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(frame);
    }
    out
}

/// One writer per browser, coalescing the latest frame per service across the
/// same 6 ms window as the legacy Python hub.
async fn serve(
    socket: WebSocket,
    hello: String,
    queue: Arc<ClientQueue>,
    _handle: ClientHandle,
) -> Result<(), ()> {
    use futures_util::StreamExt;
    let (mut sink, mut stream) = socket.split();
    write(&mut sink, Message::Text(hello.into())).await?;
    let mut pending: BTreeMap<&'static str, Vec<u8>> = BTreeMap::new();
    let mut window: Option<Instant> = None;
    let mut beat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut answered = Instant::now();
    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Pong(_))) => answered = Instant::now(),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return Ok(()),
                Some(Ok(_)) => {}
            },
            () = queue.take(&mut pending) => {
                if window.is_none() {
                    window = Some(Instant::now() + BATCH_WINDOW);
                }
            }
            () = flush_at(window) => {
                window = None;
                if pending.is_empty() {
                    continue;
                }
                let bytes = batch(pending.values());
                pending.clear();
                write(&mut sink, Message::Binary(bytes.into())).await?;
            }
            _ = beat.tick() => {
                if answered.elapsed() >= PEER_TIMEOUT {
                    return Ok(());
                }
                write(&mut sink, Message::Ping(Default::default())).await?;
            }
        }
    }
}

/// Polls msgq on one dedicated thread with the shared pure-Rust msgq and
/// compact-state encoder crates (same as the legacy Rust server's live hub).
#[cfg(target_os = "linux")]
mod owner {
    use super::{ClientQueue, IDLE_CLOSE, POLL_MAX, POLL_MIN, RETRY, spec};
    use openpilot_msgq::Subscriber;
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::{
            Arc,
            mpsc::{Receiver, RecvTimeoutError},
        },
        time::{Duration, Instant},
    };

    pub(super) enum Command {
        Register {
            id: u64,
            services: Vec<&'static str>,
            queue: Arc<ClientQueue>,
        },
        Unregister(u64),
        Shutdown,
    }

    struct Client {
        services: Vec<&'static str>,
        queue: Arc<ClientQueue>,
    }

    struct Reader {
        subscriber: Option<Subscriber>,
        interval_ms: u64,
        capacity: usize,
        next: Instant,
    }

    fn apply(command: Command, clients: &mut BTreeMap<u64, Client>) -> bool {
        match command {
            Command::Register { id, services, queue } => {
                clients.insert(id, Client { services, queue });
                true
            }
            Command::Unregister(id) => {
                clients.remove(&id);
                true
            }
            Command::Shutdown => false,
        }
    }

    fn poll_service(
        name: &'static str,
        reader: &mut Reader,
        clients: &BTreeMap<u64, Client>,
        sequences: &mut BTreeMap<&'static str, u16>,
        now: Instant,
    ) {
        if reader.subscriber.is_none() {
            match Subscriber::for_runtime(name, true, reader.capacity) {
                Ok(subscriber) => reader.subscriber = Some(subscriber),
                Err(_) => {
                    reader.next = now + RETRY;
                    return;
                }
            }
        }
        let Some(subscriber) = reader.subscriber.as_mut() else {
            return;
        };
        match subscriber.receive(Duration::ZERO) {
            Ok(Some(payload)) => {
                reader.next = now + Duration::from_millis(reader.interval_ms.max(2));
                let sequence = sequences.get(name).copied().unwrap_or(0).wrapping_add(1);
                if let Ok(frame) = openpilot_carrot_state::encode(name, &payload, sequence) {
                    sequences.insert(name, sequence);
                    for client in clients.values().filter(|client| client.services.contains(&name)) {
                        client.queue.push(name, frame.clone());
                    }
                }
            }
            _ => {
                reader.next = now + Duration::from_millis(reader.interval_ms.min(10));
            }
        }
    }

    pub(super) fn run(receiver: Receiver<Command>) {
        let mut clients: BTreeMap<u64, Client> = BTreeMap::new();
        let mut readers: BTreeMap<&'static str, Reader> = BTreeMap::new();
        let mut sequences: BTreeMap<&'static str, u16> = BTreeMap::new();
        let mut idle: Option<Instant> = None;

        loop {
            while let Ok(command) = receiver.try_recv() {
                if !apply(command, &mut clients) {
                    readers.clear();
                    return;
                }
            }
            let now = Instant::now();
            let active: BTreeSet<&'static str> = clients
                .values()
                .flat_map(|client| client.services.iter().copied())
                .collect();

            if active.is_empty() {
                if readers.is_empty() {
                    match receiver.recv() {
                        Ok(command) => {
                            if !apply(command, &mut clients) {
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                    continue;
                }
                let since = *idle.get_or_insert(now);
                let elapsed = now.saturating_duration_since(since);
                if elapsed >= IDLE_CLOSE {
                    readers.clear();
                    sequences.clear();
                    idle = None;
                    continue;
                }
                let wait = (IDLE_CLOSE - elapsed).min(Duration::from_millis(100));
                match receiver.recv_timeout(wait) {
                    Ok(command) => {
                        if !apply(command, &mut clients) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }
            idle = None;
            readers.retain(|name, _| active.contains(name));
            sequences.retain(|name, _| active.contains(name));

            let mut wait = Duration::from_millis(30);
            for &name in &active {
                let Some((_, interval_ms, capacity)) = spec(name) else {
                    continue;
                };
                let reader = readers.entry(name).or_insert(Reader {
                    subscriber: None,
                    interval_ms,
                    capacity,
                    next: now,
                });
                if reader.next > now {
                    wait = wait.min(reader.next.duration_since(now));
                    continue;
                }
                poll_service(name, reader, &clients, &mut sequences, now);
                wait = wait.min(
                    reader
                        .next
                        .saturating_duration_since(Instant::now()),
                );
            }
            let wait = wait.clamp(POLL_MIN, POLL_MAX);
            match receiver.recv_timeout(wait) {
                Ok(command) => {
                    if !apply(command, &mut clients) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_is_the_legacy_compact_script() {
        assert!(DECODER.contains("window.CarrotVisionCompact"));
        assert!(DECODER.contains("CVB1"));
        assert!(DECODER.contains("decodeFrames"));
    }

    #[test]
    fn service_table_matches_the_compact_state_schema() {
        #[cfg(target_os = "linux")]
        {
            let mut ours: Vec<&str> = SERVICES.iter().map(|(name, ..)| *name).collect();
            let mut theirs: Vec<&str> = openpilot_carrot_state::services().collect();
            ours.sort_unstable();
            theirs.sort_unstable();
            assert_eq!(ours, theirs);
        }
        assert_eq!(SERVICES.len(), 21);
        assert_eq!(spec("carState"), Some(("carState", 16, SMALL_QUEUE)));
        assert_eq!(spec("modelV2"), Some(("modelV2", 50, BIG_QUEUE)));
        assert_eq!(spec("controlsState"), Some(("controlsState", 30, MEDIUM_QUEUE)));
        assert_eq!(spec("nope"), None);
    }

    #[test]
    fn services_query_is_validated_like_the_legacy_hub() {
        assert_eq!(
            requested_services(Some("services=carState%2CmodelV2%2CcarState")),
            Ok(vec!["carState", "modelV2"])
        );
        assert_eq!(
            requested_services(Some("services=carState%2C%20liveCalibration")),
            Ok(vec!["carState", "liveCalibration"])
        );
        assert_eq!(
            requested_services(Some("x=1&services=carState,liveTracks")),
            Ok(vec!["carState", "liveTracks"])
        );
        assert_eq!(
            requested_services(Some("services=")),
            Err((StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest))
        );
        assert_eq!(
            requested_services(Some("x=1")),
            Err((StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest))
        );
        assert_eq!(
            requested_services(None),
            Err((StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest))
        );
        assert_eq!(
            requested_services(Some("services=carState,bogus")),
            Err((StatusCode::NOT_FOUND, ErrorCode::NotFound))
        );
    }

    #[test]
    fn a_batch_carries_length_prefixed_frames() {
        let frames = vec![b"CVS1aaa".to_vec(), b"CVS1bb".to_vec()];
        let out = batch(frames.iter());
        assert_eq!(&out[..4], b"CVB1");
        assert_eq!(u16::from_le_bytes([out[4], out[5]]), 2);
        assert_eq!(u32::from_le_bytes([out[6], out[7], out[8], out[9]]), 7);
        assert_eq!(&out[10..17], b"CVS1aaa");
        assert_eq!(u32::from_le_bytes([out[17], out[18], out[19], out[20]]), 6);
        assert_eq!(&out[21..27], b"CVS1bb");
        assert_eq!(out.len(), 27);
    }

    #[cfg(target_os = "linux")]
    mod live {
        use super::super::*;
        use crate::http::{Access, router};
        use futures_util::StreamExt;
        use tokio::net::TcpListener;

        fn car_state_event(speed: f32) -> Vec<u8> {
            let mut message = capnp::message::Builder::new_default();
            {
                let mut event = message.init_root::<openpilot_cereal::log_capnp::event::Builder>();
                let mut car = event.reborrow().init_car_state();
                car.set_v_ego(speed);
                car.set_steering_angle_deg(-1.5);
            }
            capnp::serialize::write_message_to_words(&message)
        }

        fn cleanup_queues() {
            for suffix in ["", ".rust-publisher-lock"] {
                let path = format!("/dev/shm/msgq_carState{suffix}");
                let _ = std::fs::remove_file(path);
            }
        }

        #[tokio::test]
        async fn legacy_cv4_route_streams_compact_frames() {
            // A subscriber only sees samples published after it joined, as on
            // the device where the publishers run continuously.
            cleanup_queues();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = router(Access::new(addr));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            // Publish carState samples to the runtime msgq namespace the legacy
            // server uses (/dev/shm/msgq_carState).
            let mut publisher = openpilot_msgq::Publisher::for_runtime("carState", SMALL_QUEUE).unwrap();
            let event = car_state_event(12.5);

            let url = format!("ws://{addr}{COMPACT_STATE}?services=carState%2CcarState");
            let (mut socket, response) = tokio_tungstenite::connect_async(url).await.unwrap();
            assert_eq!(response.status().as_u16(), 101);
            let hello = match socket.next().await.unwrap().unwrap() {
                tokio_tungstenite::tungstenite::Message::Text(text) => text.to_string(),
                other => panic!("expected hello text, got {other:?}"),
            };
            let hello: serde_json::Value = serde_json::from_str(&hello).unwrap();
            assert_eq!(hello["mode"], "carrot-state-v1");
            assert_eq!(hello["services"], serde_json::json!(["carState"]));

            let mut received = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let _ = publisher.send(&event);
                if let Ok(message) = tokio::time::timeout(Duration::from_millis(50), socket.next()).await {
                    received = message;
                    break;
                }
            }
            let message = received.expect("no compact frame within 5s").unwrap();
            let bytes = match message {
                tokio_tungstenite::tungstenite::Message::Binary(bytes) => bytes.to_vec(),
                other => panic!("expected binary batch, got {other:?}"),
            };
            assert_eq!(&bytes[..4], b"CVB1");
            let count = u16::from_le_bytes([bytes[4], bytes[5]]);
            assert_eq!(count, 1);
            let len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
            let frame = &bytes[10..10 + len];
            assert_eq!(&frame[..4], b"CVS1");
            assert_eq!(frame[4], 1, "carState service id");
            assert!(u16::from_le_bytes([frame[6], frame[7]]) >= 1, "sequence");
            let v_ego = f32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            assert!((v_ego - 12.5).abs() < 1e-4, "vEgo {v_ego}");

            drop(socket);
            drop(publisher);
            server.abort();
            cleanup_queues();
        }

        #[tokio::test]
        async fn legacy_cv4_errors_match_status_codes() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = router(Access::new(addr));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let missing = tokio_tungstenite::connect_async(format!("ws://{addr}{COMPACT_STATE}"))
                .await
                .unwrap_err();
            let tokio_tungstenite::tungstenite::Error::Http(response) = missing else {
                panic!("expected HTTP error, got {missing}");
            };
            assert_eq!(response.status().as_u16(), 400);

            let unknown =
                tokio_tungstenite::connect_async(format!("ws://{addr}{COMPACT_STATE}?services=nope"))
                    .await
                    .unwrap_err();
            let tokio_tungstenite::tungstenite::Error::Http(response) = unknown else {
                panic!("expected HTTP error");
            };
            assert_eq!(response.status().as_u16(), 404);
        }
    }
}
