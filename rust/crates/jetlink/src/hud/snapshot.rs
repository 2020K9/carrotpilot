//! `hud_protocol.SnapshotBuilder` + `hud_publisher.py`: a low-priority worker
//! that builds one read-only display snapshot every 100 ms.
//!
//! Each cereal event travels as its own serialized bytes (base64), exactly what
//! the Jetson renderer's `RemoteSubMaster` decodes; params travel raw.
use super::{camera::Camera, nav_map::NavPreviewPublisher, scheduling::DisplayScheduler, Shared};
use base64::{engine::general_purpose::STANDARD, Engine};
use capnp::message::ReaderOptions;
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::state::{Options, State};
use openpilot_msgq::{MultiSubscriber, Subscription};
use serde_json::{json, Map, Value};
use std::{
    io::Cursor,
    net::{IpAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

pub const SERVICES: [&str; 26] = [
    "carState",
    "carParams",
    "modelV2",
    "radarState",
    "liveTracks",
    "longitudinalPlan",
    "lateralPlan",
    "controlsState",
    "selfdriveState",
    "carControl",
    "carOutput",
    "deviceState",
    "roadCameraState",
    "cameraOdometry",
    "liveCalibration",
    "livePose",
    "drivingModelData",
    "liveDelay",
    "liveParameters",
    "liveTorqueParameters",
    "navInstruction",
    "navInstructionCarrot",
    "navRoute",
    "carrotMan",
    "carrotNavi",
    "wideRoadCameraState",
];
pub const PARAMS: [&str; 41] = [
    "ClusterHud",
    "ClusterHudDebug",
    "ClusterHudBrightness",
    "ClusterHudOrientation",
    "ClusterHudMirror",
    "ClusterHudTheme",
    "ClusterHudRadarInfo",
    "ClusterHudRadarDisplay",
    "ClusterHudRadarSourceColor",
    "ClusterHudCameraViewMode",
    "ClusterHudPanelLayout",
    "ClusterHudScreenMode",
    // 2026-12-19 (준이님 "hud프레임도 당근웹에서 조정가능하게해"): carrot web JetsonHudFps
    // (5..30, default 10) drives the Jetson HUD render loop through the snapshot.
    "JetsonHudFps",
    "ShowPlotMode",
    "LanguageSetting",
    "IsMetric",
    "ShowDateTime",
    "IsOnroad",
    "CarParams",
    "CalibrationParams",
    "CustomSteerRatio",
    "SteerActuatorDelay",
    "LateralAccelerationFactor",
    "UsbGpuActive",
    // The K9 HUD (대감님 HUD) reads these on the vehicle; without them a Jetson
    // panel falls back to defaults (K9 D cards/season switches, the five
    // lat lines above the TPMS car). K9HudNavdy was removed 12/24 with the K9
    // D Navdy layout (the K9 now uses the standard cluster HUD).
    "ClusterHudK9Style",
    "K9MeterSeason",
    "CustomSR",
    "SteerRatioRate",
    "LateralTorqueCustom",
    "LateralTorqueAccelFactor",
    "LateralTorqueFriction",
    // 2026-12-24: the rest of the learned steering values on the Jetson HUD panel - laneless centring
    // strength (%, controlsd centering_strength.rs) and Kova low-speed lane-centre shifts JSON
    // (kova.rs LearnedWriter -> KovaLaneCenteringLearned).
    "LanelessCenteringLearned",
    "KovaLaneCenteringLearned",
    "LiveDelay",
    "LiveTorqueParameters",
    "LiveParameters",
    "LiveParametersV2",
    "UsbGpuLoading",
    // 11/24 18:29: the comma repository/branch/commit, shown small at the HUD
    // bottom-left (hud_health `repo_lines`: C4 line owner/commit, remote check).
    "GitRemote",
    "GitBranch",
    "GitCommit",
];
/// Bounded display allocation on both ends.
pub const MAX_SNAPSHOT: usize = 96 * 1024;
const INDICATOR_DISPLAY: &str = "/dev/shm/carrot-indicator-display.json";

/// `encode_snapshot`: optional parts give way, in carrot's order, before the
/// snapshot may exceed its bounded display allocation.
pub fn encode(mut record: Map<String, Value>) -> Result<Vec<u8>, &'static str> {
    if let Some(indicator) = record.get_mut("indicator_display") {
        if indicator["origin"] == "manual_turn" {
            // Older HUD bundles only know the driver-indicator origin.
            indicator["origin"] = json!("manual");
        }
    }
    let size =
        |record: &Map<String, Value>| serde_json::to_vec(record).map_err(|_| "HUD snapshot JSON");
    let mut data = size(&record)?;
    if data.len() > MAX_SNAPSHOT {
        // Optional signal metadata must not evict a camera or NAV image.
        record.remove("indicator_display");
        record.remove("signal_display");
        data = size(&record)?;
    }
    if data.len() > MAX_SNAPSHOT {
        record.insert("cameras".into(), json!({}));
        data = size(&record)?;
    }
    if data.len() > MAX_SNAPSHOT {
        record.remove("nav_map_preview");
        data = size(&record)?;
    }
    if data.len() > MAX_SNAPSHOT {
        if let Some(events) = record.get_mut("events").and_then(Value::as_object_mut) {
            events.remove("navRoute");
        }
        data = size(&record)?;
    }
    if data.len() > MAX_SNAPSHOT {
        return Err("HUD snapshot exceeds bounded display allocation");
    }
    Ok(data)
}

fn valid_address(value: &str) -> Option<String> {
    let value = value.trim();
    let (address, scope) = value
        .split_once('%')
        .map_or((value, None), |(address, scope)| (address, Some(scope)));
    if scope.is_some_and(|scope| scope.is_empty() || scope.contains('%')) {
        return None;
    }
    match address.parse::<IpAddr>().ok()? {
        IpAddr::V4(v4)
            if scope.is_none()
                && !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_link_local() =>
        {
            Some(v4.to_string())
        }
        IpAddr::V6(v6)
            if !v6.is_unspecified() && !v6.is_loopback() && !v6.is_unicast_link_local() =>
        {
            Some(scope.map_or_else(|| v6.to_string(), |scope| format!("{v6}%{scope}")))
        }
        _ => None,
    }
}

fn socket_address() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    valid_address(&socket.local_addr().ok()?.ip().to_string())
}

/// `hud_protocol.PARAM_LIMITS` (base64 bytes). Only the capnp Params this build
/// rebuilds from a field list are capped here: CarParams and CalibrationParams
/// travel whole as before, so no ceiling of the receiver may silently empty a
/// panel that had a value.
fn param_limit(key: &str) -> Option<usize> {
    match key {
        "LiveDelay" | "LiveTorqueParameters" | "LiveParametersV2" => Some(256),
        _ => None,
    }
}

/// `hud_protocol.display_param`: a Param as the HUD reads it. capnp Params keep
/// only the fields the K9 HUD names (LiveTorqueParameters' cached point cloud
/// alone can reach 512 KB), and carrot's LiveParameters JSON keeps steerRatio.
fn display_param(key: &str, bytes: Vec<u8>) -> Option<Vec<u8>> {
    match key {
        "LiveParameters" => live_parameters_json(&bytes),
        // The service identity inside the event decides; a Param holding another
        // service is left out, as the receiver would reject it anyway.
        "LiveDelay" | "LiveParametersV2" | "LiveTorqueParameters" => capnp_fields(&bytes),
        _ => Some(bytes),
    }
}

fn live_parameters_json(bytes: &[u8]) -> Option<Vec<u8>> {
    // Unparsable JSON leaves the HUD nothing to read, so nothing is sent.
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let mut kept = Map::new();
    if let Some(ratio) = value.get("steerRatio") {
        kept.insert("steerRatio".into(), ratio.clone());
    }
    serde_json::to_vec(&Value::Object(kept)).ok()
}

/// One cereal event carrying only the fields `hud_protocol.PARAM_FIELDS` lists
/// for these Params; logMonoTime and valid travel with it as on a topic.
fn capnp_fields(bytes: &[u8]) -> Option<Vec<u8>> {
    let message = capnp::serialize::read_message(Cursor::new(bytes), ReaderOptions::new()).ok()?;
    let source = message.get_root::<event::Reader<'_>>().ok()?;
    let mut out = capnp::message::Builder::new_default();
    let mut target = out.init_root::<event::Builder<'_>>();
    target.set_log_mono_time(source.get_log_mono_time());
    target.set_valid(source.get_valid());
    match source.which().ok()? {
        event::LiveDelay(value) => {
            let value = value.ok()?;
            let mut delay = target.init_live_delay();
            delay.set_lateral_delay(value.get_lateral_delay());
            delay.set_lateral_delay_estimate(value.get_lateral_delay_estimate());
            delay.set_cal_perc(value.get_cal_perc());
            if let Ok(status) = value.get_status() {
                delay.set_status(status);
            }
        }
        event::LiveParameters(value) => {
            let value = value.ok()?;
            let mut parameters = target.init_live_parameters();
            parameters.set_valid(value.get_valid());
            parameters.set_angle_offset_deg(value.get_angle_offset_deg());
            parameters.set_angle_offset_average_deg(value.get_angle_offset_average_deg());
            parameters.set_stiffness_factor(value.get_stiffness_factor());
            parameters.set_steer_ratio(value.get_steer_ratio());
            parameters.set_sensor_valid(value.get_sensor_valid());
            parameters.set_posenet_valid(value.get_posenet_valid());
            parameters.set_roll(value.get_roll());
        }
        event::LiveTorqueParameters(value) => {
            let value = value.ok()?;
            let mut torque = target.init_live_torque_parameters();
            torque.set_version(value.get_version());
            torque.set_live_valid(value.get_live_valid());
            torque.set_lat_accel_factor_raw(value.get_lat_accel_factor_raw());
            torque.set_friction_coefficient_raw(value.get_friction_coefficient_raw());
            torque.set_lat_accel_factor_filtered(value.get_lat_accel_factor_filtered());
            torque.set_friction_coefficient_filtered(value.get_friction_coefficient_filtered());
            torque.set_cal_perc(value.get_cal_perc());
        }
        _ => return None,
    }
    Some(capnp::serialize::write_message_to_words(&out))
}

/// `hud_protocol.comma_source`: where this comma runs from and the big model it
/// selected this boot, for the Jetson HUD bottom-left C line; null when it
/// cannot be read (the HUD shows '?', never a guess).
fn comma_source() -> Value {
    let repository = std::env::var_os("OPENPILOT_BASEDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/openpilot"));
    let model = selected_model_name(&repository).map_or(Value::Null, Value::String);
    json!({"path": repository.to_string_lossy(), "model": model})
}

/// `common/big_model_catalog.selected()`: the catalog name of the model frozen
/// for this boot, or of the branch default when nothing was frozen.
fn selected_model_name(repository: &Path) -> Option<String> {
    let storage = std::env::var_os("CARROT_BIG_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if Path::new("/TICI").is_file() {
                PathBuf::from("/data/media/0/carrot/models")
            } else {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join(".comma/models")
            }
        });
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let boot = boot.trim();
    let frozen = crate::status::read_json(&storage.join("boot-selection.json"));
    let key = frozen["selected"]
        .as_str()
        .filter(|_| frozen["boot"].as_str() == Some(boot))
        .unwrap_or("n16");
    let catalog = crate::status::read_json(
        &repository.join("openpilot/selfdrive/modeld/model_catalog/catalog.json"),
    );
    catalog[key]["name"].as_str().map(str::to_owned)
}

/// The peer runs a model (N16 Nav or Springbok 1.0), active and reported within
/// 2.5 s. The 12/02 NOO badge on the external HUD; 12/20 "aoo.atc불도 포함시켜"
/// counts any active Jetson model, not only the nav_map one.
fn jetson_model_active(model: &Value, now: f64) -> bool {
    let updated = model["updated"].as_f64().unwrap_or(f64::NAN);
    model["active"].as_bool() == Some(true) && (0. ..2.5).contains(&(now - updated))
}

fn integer(bytes: Option<Vec<u8>>) -> i64 {
    bytes
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .map_or(0, |value| value as i64)
}

/// The P·I·F·D learner's held gains from the latest `controlsState` event
/// (`ControlsState.lateralLearn`): Kp, Ki, Kf, Kd as decimal text, sent as
/// Params (`LateralPifKp/Ki/Kf/Kd`) for the Jetson HUD's learned-only steering
/// lines (it shows them in web units x 100: 1.00 -> 100). Empty while the
/// learner is off (mode <= 0) or values are not finite, so the HUD shows '-'.
fn learned_pif_params(cached: &Map<String, Value>) -> Vec<(&'static str, String)> {
    const KEYS: [&str; 4] = [
        "LateralPifKp",
        "LateralPifKi",
        "LateralPifKf",
        "LateralPifKd",
    ];
    let Some(encoded) = cached.get("controlsState").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return Vec::new();
    };
    let Ok(message) = capnp::serialize::read_message(Cursor::new(bytes), ReaderOptions::new())
    else {
        return Vec::new();
    };
    let Ok(root) = message.get_root::<event::Reader<'_>>() else {
        return Vec::new();
    };
    let Ok(event::Which::ControlsState(Ok(state))) = root.which() else {
        return Vec::new();
    };
    let Ok(learn) = state.get_lateral_learn() else {
        return Vec::new();
    };
    if learn.get_mode() <= 0 {
        return Vec::new();
    }
    let values = [
        learn.get_kp_applied(),
        learn.get_ki_applied(),
        learn.get_kf_applied(),
        learn.get_kd_applied(),
    ];
    KEYS.iter()
        .zip(values)
        .filter_map(|(key, value)| {
            let value = f64::from(value);
            (value.is_finite() && value >= 0.).then(|| (*key, format!("{value:.4}")))
        })
        .collect()
}

struct Builder {
    subscriber: MultiSubscriber,
    state: State,
    names: Vec<&'static str>,
    cached: Map<String, Value>,
    params: Option<openpilot_params::Params>,
    settings: Map<String, Value>,
    next_params: f64,
    cache: std::path::PathBuf,
    release: Option<Value>,
    comma_source: Value,
    jetlink_nav_model_active: bool,
    jetlink_roundtrip_ms: Option<f64>,
    network: Option<String>,
    next_network: f64,
    label: String,
    next_label: f64,
    camera: Option<Camera>,
    nav_map: Option<NavPreviewPublisher>,
}
impl Builder {
    fn new(nav_map: bool) -> Result<Self, String> {
        // A service this build does not know is left out, not fatal.
        let names: Vec<&'static str> = SERVICES
            .iter()
            .copied()
            .filter(|name| openpilot_messaging::services::lookup(name).is_some())
            .collect();
        let state = State::new(&names, Options::default()).map_err(|e| e.to_string())?;
        let specifications: Vec<_> = state
            .topics()
            .iter()
            .map(|topic| Subscription {
                endpoint: topic.service.name,
                capacity: topic.service.queue_size,
                polled: topic.polled,
            })
            .collect();
        let subscriber =
            MultiSubscriber::for_runtime(&specifications).map_err(|e| e.to_string())?;
        Ok(Self {
            subscriber,
            state,
            names,
            cached: Map::new(),
            params: openpilot_params::Params::for_runtime().ok(),
            settings: Map::new(),
            next_params: 0.,
            cache: crate::jetson_pick::default_cache_dir(),
            release: crate::jetson_pick::release_json(&crate::jetson_pick::default_cache_dir()),
            comma_source: comma_source(),
            jetlink_nav_model_active: false,
            jetlink_roundtrip_ms: None,
            network: None,
            next_network: 0.,
            label: String::new(),
            next_label: 0.,
            camera: None,
            nav_map: nav_map.then(NavPreviewPublisher::default),
        })
    }

    fn param(&self, key: &str) -> Option<Vec<u8>> {
        self.params.as_ref()?.get(key).ok().flatten()
    }

    /// Previews only while a panel can show them: a fresh host panel or the
    /// car's own USB panel, and onroad or in HUD debug.
    fn camera_previews(&mut self, shared: &Arc<Shared>) -> Value {
        let enabled = (shared.host_display() || integer(self.param("ClusterHud")) == 1)
            && (self.param("IsOnroad").is_some_and(|v| v == b"1")
                || integer(self.param("ClusterHudDebug")) >= 1);
        if enabled && self.camera.is_none() {
            match Camera::spawn(shared) {
                Ok(camera) => self.camera = Some(camera),
                Err(error) => eprintln!("jetlink camera previews unavailable: {error}"),
            }
        } else if !enabled {
            self.camera = None;
        }
        self.camera
            .as_ref()
            .map_or_else(|| json!({}), Camera::latest)
    }

    fn packet(&mut self, shared: &Arc<Shared>) -> Result<Vec<u8>, String> {
        let now = super::monotonic();
        let messages = self
            .subscriber
            .receive(Duration::ZERO)
            .map_err(|e| e.to_string())?;
        let mut raw = Vec::with_capacity(messages.len());
        for message in messages {
            if let Some(name) = self.names.get(message.index) {
                self.cached
                    .insert((*name).into(), json!(STANDARD.encode(&message.bytes)));
            }
            raw.push(message.bytes);
        }
        self.state
            .update_with_clock(&raw, || now)
            .map_err(|e| e.to_string())?;
        if now >= self.next_params {
            self.release = crate::jetson_pick::release_json(&self.cache);
            self.settings = PARAMS
                .iter()
                .filter_map(|key| {
                    let value = STANDARD.encode(display_param(key, self.param(key)?)?);
                    if param_limit(key).is_some_and(|limit| value.len() > limit) {
                        return None;
                    }
                    Some(((*key).to_owned(), json!(value)))
                })
                .collect();
            for (key, value) in learned_pif_params(&self.cached) {
                self.settings
                    .insert(key.to_owned(), json!(STANDARD.encode(value)));
            }
            self.next_params = now + 1.;
        }
        if now >= self.next_network {
            self.network = self
                .param("NetworkAddress")
                .and_then(|value| valid_address(&String::from_utf8_lossy(&value)))
                .or_else(socket_address);
            self.next_network = now + 2.;
        }
        if now >= self.next_label {
            let saved = crate::status::read_json(Path::new(crate::status::LINK_STATUS));
            let link = crate::status::read_fresh(Path::new(crate::status::LINK_STATUS), now);
            let model = crate::status::read_fresh(Path::new(crate::status::MODEL_STATUS), now);
            self.label = crate::status::badge(&saved, &link, &model, now)
                .filter(|badge| badge.style == "active")
                .map_or_else(String::new, |badge| badge.text);
            // 12/02: the external HUD's NOO badge and the round trip
            // line read the peer model's own status, never a guess.
            self.jetlink_nav_model_active = jetson_model_active(&model, now);
            self.jetlink_roundtrip_ms = (model["active"].as_bool() == Some(true))
                .then(|| model["roundtrip_ms"].as_f64())
                .flatten();
            self.next_label = now + 1.;
        }
        let (mut received, mut mono, mut valid, mut alive) =
            (Map::new(), Map::new(), Map::new(), Map::new());
        for topic in self.state.topics() {
            let name = topic.service.name.to_owned();
            received.insert(name.clone(), json!(topic.receive_time));
            mono.insert(name.clone(), json!(topic.log_mono_time));
            // carrot's SubMaster reports an unseen service as valid.
            valid.insert(name.clone(), json!(topic.valid || !topic.seen));
            alive.insert(name, json!(topic.alive));
        }
        let mut record = Map::new();
        record.insert("version".into(), json!(1));
        record.insert("schema".into(), json!(2));
        record.insert("sent".into(), json!(now));
        record.insert("events".into(), Value::Object(self.cached.clone()));
        record.insert("params".into(), Value::Object(self.settings.clone()));
        if let Some(release) = &self.release {
            record.insert("jetson_release".into(), release.clone());
        }
        record.insert("vehicle_network_address".into(), json!(self.network));
        record.insert("external_compute_label".into(), json!(self.label));
        record.insert("received".into(), Value::Object(received));
        record.insert("mono".into(), Value::Object(mono));
        record.insert("valid".into(), Value::Object(valid));
        record.insert("alive".into(), Value::Object(alive));
        record.insert("cameras".into(), self.camera_previews(shared));
        record.insert(
            "signal_display".into(),
            super::signal::signal_packet(now, self.params.as_ref()),
        );
        record.insert(
            "jetlink_nav_model_active".into(),
            json!(self.jetlink_nav_model_active),
        );
        record.insert(
            "jetlink_roundtrip_ms".into(),
            json!(self.jetlink_roundtrip_ms),
        );
        record.insert("comma_source".into(), self.comma_source.clone());
        let indicator = std::fs::read(INDICATOR_DISPLAY)
            .ok()
            .filter(|raw| raw.len() <= 1024)
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|value| openpilot_blink::display::clean(&value, now));
        record.insert("indicator_display".into(), json!(indicator));
        let screen_mode_seven = self.settings.get("ClusterHudScreenMode") == Some(&json!("Nw=="));
        if let Some(preview) = self
            .nav_map
            .as_mut()
            .and_then(|nav| nav.packet(screen_mode_seven, now))
        {
            record.insert("nav_map_preview".into(), preview);
        }
        encode(record).map_err(str::to_owned)
    }
}

pub(super) fn write_connected(connected: bool) {
    if let Ok(params) = openpilot_params::Params::for_runtime() {
        if let Err(error) = params.put_bool("ClusterHudConnected", connected) {
            eprintln!("jetlink ClusterHudConnected: {error}");
        }
    }
}

pub(super) fn run(shared: &Arc<Shared>, nav_map: bool, log_dir: Option<std::path::PathBuf>) {
    let mut scheduler = DisplayScheduler::new();
    scheduler.update();
    let mut builder = None;
    let mut next_warning = Instant::now();
    while !shared.stopped() {
        let started = Instant::now();
        scheduler.update();
        match shared.connected_param.swap(0, Ordering::AcqRel) {
            1 => write_connected(false),
            2 => write_connected(true),
            _ => {}
        }
        if builder.is_none() {
            match Builder::new(nav_map) {
                Ok(value) => builder = Some(value),
                Err(error) => {
                    if started >= next_warning {
                        crate::diag::log_dedup(
                            log_dir.as_deref(),
                            format!("hud snapshot builder unavailable: {error}"),
                        );
                        next_warning = started + Duration::from_secs(2);
                    }
                }
            }
        }
        if let Some(builder) = &mut builder {
            match builder.packet(shared) {
                Ok(packet) => {
                    if let Ok(mut slot) = shared.packet.lock() {
                        *slot = Some((crate::now_ns(), Arc::new(packet)));
                    }
                }
                Err(error) => {
                    // A transient failure expires the last snapshot; retry here
                    // without disturbing the active model session.
                    if let Ok(mut slot) = shared.packet.lock() {
                        *slot = None;
                    }
                    if started >= next_warning {
                        crate::diag::log_dedup(
                            log_dir.as_deref(),
                            format!("hud snapshot unavailable: {error}"),
                        );
                        next_warning = started + Duration::from_secs(2);
                    }
                }
            }
        }
        super::pause(
            shared,
            Duration::from_millis(100).saturating_sub(started.elapsed()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_snapshots_drop_optional_parts_in_carrots_order() {
        let big = "x".repeat(MAX_SNAPSHOT);
        let mut record = Map::new();
        record.insert("version".into(), json!(1));
        record.insert("events".into(), json!({"carState":"AA=="}));
        record.insert("cameras".into(), json!({"road":{"jpeg":big}}));
        record.insert("signal_display".into(), json!({"version":1}));
        record.insert("indicator_display".into(), json!({"origin":"manual_turn"}));
        let data: Value = serde_json::from_slice(&encode(record).unwrap()).unwrap();
        assert_eq!(data["cameras"], json!({}));
        assert!(data.get("signal_display").is_none());
        assert_eq!(data["events"]["carState"], "AA==");
    }

    #[test]
    fn manual_turn_is_sent_as_manual_for_older_bundles() {
        let mut record = Map::new();
        record.insert("indicator_display".into(), json!({"origin":"manual_turn"}));
        let data: Value = serde_json::from_slice(&encode(record).unwrap()).unwrap();
        assert_eq!(data["indicator_display"]["origin"], "manual");
    }

    #[test]
    fn network_addresses_reject_unusable_ones() {
        assert_eq!(
            valid_address(" 192.168.0.5\n").as_deref(),
            Some("192.168.0.5")
        );
        assert_eq!(valid_address("127.0.0.1"), None);
        assert_eq!(valid_address("169.254.1.1"), None);
        assert_eq!(valid_address("fe80::1%wlan0"), None);
    }

    #[test]
    fn the_noo_badge_needs_an_active_fresh_jetson_model_report() {
        let now = 100.;
        assert!(jetson_model_active(
            &json!({"active":true,"nav_model":true,"updated":99.5}),
            now
        ));
        // 12/20: Springbok 1.0 has no nav_map input (nav_model=false) and still lights NOO.
        assert!(jetson_model_active(
            &json!({"active":true,"nav_model":false,"updated":99.5}),
            now
        ));
        assert!(jetson_model_active(
            &json!({"active":true,"updated":99.5}),
            now
        ));
        // A report older than 2.5 s is not a running model.
        assert!(!jetson_model_active(
            &json!({"active":true,"nav_model":true,"updated":97.}),
            now
        ));
        assert!(!jetson_model_active(
            &json!({"active":true,"nav_model":false,"updated":97.}),
            now
        ));
        assert!(!jetson_model_active(
            &json!({"active":false,"nav_model":true,"updated":99.5}),
            now
        ));
        assert!(!jetson_model_active(&json!({}), now));
    }

    #[test]
    fn text_params_travel_as_they_are_and_live_parameters_keep_steer_ratio() {
        assert_eq!(param_limit("GitBranch"), None);
        assert_eq!(param_limit("LiveTorqueParameters"), Some(256));
        assert_eq!(
            display_param("GitCommit", b"0fc81760".to_vec()),
            Some(b"0fc81760".to_vec())
        );
        assert_eq!(
            display_param(
                "LiveParameters",
                br#"{"steerRatio":0.9,"stiffnessFactor":1.0}"#.to_vec()
            ),
            Some(br#"{"steerRatio":0.9}"#.to_vec())
        );
        assert_eq!(display_param("LiveParameters", b"not json".to_vec()), None);
    }

    #[test]
    fn a_capnp_param_keeps_its_service_and_the_hud_fields() {
        let mut out = capnp::message::Builder::new_default();
        let mut target = out.init_root::<event::Builder<'_>>();
        target.set_log_mono_time(7);
        let mut delay = target.init_live_delay();
        delay.set_lateral_delay(0.1);
        delay.set_cal_perc(42);
        let bytes = capnp::serialize::write_message_to_words(&out);
        let shown = capnp_fields(&bytes).expect("a liveDelay event is rebuilt");
        let message =
            capnp::serialize::read_message(Cursor::new(&shown[..]), ReaderOptions::new()).unwrap();
        let reader = message.get_root::<event::Reader<'_>>().unwrap();
        assert!(matches!(reader.which().unwrap(), event::LiveDelay(_)));
        // Anything that is not one of these events is left out, never guessed.
        assert!(capnp_fields(b"not a cereal event").is_none());
    }

    #[test]
    fn live_parameters_param_keeps_the_learned_angle_average_and_centering_keys_are_sent() {
        let mut out = capnp::message::Builder::new_default();
        let mut root = out.init_root::<event::Builder<'_>>();
        root.set_log_mono_time(9);
        {
            let mut lp = root.reborrow().init_live_parameters();
            lp.set_valid(true);
            lp.set_angle_offset_deg(-0.4);
            lp.set_angle_offset_average_deg(0.12);
            lp.set_stiffness_factor(1.03);
            lp.set_steer_ratio(13.4);
        }
        let bytes = capnp::serialize::write_message_to_words(&out);
        let shown = capnp_fields(&bytes).expect("a liveParameters event is rebuilt");
        let message =
            capnp::serialize::read_message(Cursor::new(&shown[..]), ReaderOptions::new()).unwrap();
        let reader = message.get_root::<event::Reader<'_>>().unwrap();
        let event::LiveParameters(Ok(lp)) = reader.which().unwrap() else {
            panic!("not a liveParameters event");
        };
        assert_eq!(lp.get_angle_offset_average_deg(), 0.12);
        assert_eq!(lp.get_angle_offset_deg(), -0.4);
        assert_eq!(lp.get_stiffness_factor(), 1.03);
        // 2026-12-24: the learned laneless / Kova values are comma Params the Jetson HUD now receives.
        assert!(PARAMS.contains(&"LanelessCenteringLearned"));
        assert!(PARAMS.contains(&"KovaLaneCenteringLearned"));
    }

    #[test]
    fn learned_pif_gains_travel_as_params_only_while_the_learner_is_on() {
        let mut out = capnp::message::Builder::new_default();
        let mut event_root = out.init_root::<event::Builder<'_>>();
        event_root.set_log_mono_time(3);
        let mut state = event_root.init_controls_state();
        let mut learn = state.reborrow().init_lateral_learn();
        learn.set_mode(2);
        learn.set_kp_applied(1.035);
        learn.set_ki_applied(0.1);
        learn.set_kf_applied(0.995);
        learn.set_kd_applied(0.5);
        let mut cached = Map::new();
        cached.insert(
            "controlsState".into(),
            json!(STANDARD.encode(capnp::serialize::write_message_to_words(&out))),
        );
        let values: std::collections::HashMap<_, _> =
            learned_pif_params(&cached).into_iter().collect();
        assert_eq!(
            values.get("LateralPifKp").map(String::as_str),
            Some("1.0350")
        );
        assert_eq!(
            values.get("LateralPifKi").map(String::as_str),
            Some("0.1000")
        );
        assert_eq!(
            values.get("LateralPifKf").map(String::as_str),
            Some("0.9950")
        );
        assert_eq!(
            values.get("LateralPifKd").map(String::as_str),
            Some("0.5000")
        );
        assert!(learned_pif_params(&Map::new()).is_empty());
        // Learner off (mode 0): nothing is carried, the HUD shows '-'.
        let mut out = capnp::message::Builder::new_default();
        let mut event_root = out.init_root::<event::Builder<'_>>();
        event_root.set_log_mono_time(4);
        let mut state = event_root.init_controls_state();
        state.reborrow().init_lateral_learn().set_mode(0);
        let mut off = Map::new();
        off.insert(
            "controlsState".into(),
            json!(STANDARD.encode(capnp::serialize::write_message_to_words(&out))),
        );
        assert!(learned_pif_params(&off).is_empty());
    }
}
