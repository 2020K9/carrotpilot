//! Kova steering adapter for controlsd (Param `ControlMode` = 2).
//!
//! `ControlMode` is re-read every 20 frames (0.2 s), whatever the cruise or
//! the car's speed, so a choice made in the 당근웹 도구 page or the app applies
//! at once. On a `ControlMode` change the per-mode settings profile
//! (`ControlModeProfiles`, see `openpilot_kova_control::profile`) is swapped
//! first so each mode keeps its own settings. In Kova mode the
//! laneless curvature correction comes from `openpilot-kova-control` (the
//! KovaPilot lane centering: lane-centre pursuit/integral above 30 km/h and
//! the learned low-speed centring below it) in place of carrot's centering,
//! lane-change boost, pocket hold and curve/turn gains. Everything else stays
//! the Rust controller: the model curvature base, the laneless smoothing, the
//! curvature limits, the lateral PID/torque with the K9 tuning, PIF, the
//! 당근 내비 lane-line speed, the HUD and the vehicle parameters.
//!
//! The two 당근웹 세부 스위치 of this half are read at the same start:
//! `KovaLaneCentering` (the above 30 km/h centring) and
//! `KovaLowSpeedCentering` (the below 30 km/h learner). Either one off stops
//! only its own correction.

use crate::config::Config;
use crate::inputs::Inputs;
use crate::parameters::Parameters;
use crate::Error;
use openpilot_kova_control::centering::{Inputs as CenteringInputs, LaneCentering, LEARNED_PARAM};
use openpilot_kova_control::{profile, ControlMode, PARAM_KEY};
use std::sync::mpsc::{channel, Sender};

/// Param text of the above 30 km/h centring switch (default on).
pub const CENTERING_SWITCH: &str = "KovaLaneCentering";
/// Param text of the below 30 km/h learner switch (default on).
pub const LOW_SPEED_SWITCH: &str = "KovaLowSpeedCentering";
/// The low-speed-only reset action; never restored by a control-mode profile.
pub const LEARN_RESET: &str = "KovaLaneCenteringReset";

/// Writes the learned low-speed values off the control loop: a Param put
/// fsyncs, and a 100 Hz frame must not wait for the disk. The worker owns its
/// own Params handle and the newest value wins.
pub struct LearnedWriter {
    sender: Sender<String>,
}

impl LearnedWriter {
    /// Saves are infrequent (minute/release/reset). An unbounded sender must
    /// not drop a reset behind eight pending saves or block the control loop.
    /// The worker drains to the newest value before each disk write.
    pub fn spawn(params: openpilot_params::Params) -> std::io::Result<Self> {
        let (sender, receiver) = channel::<String>();
        std::thread::Builder::new()
            .name("kova-learned".into())
            .spawn(move || {
                while let Ok(mut text) = receiver.recv() {
                    while let Ok(newer) = receiver.try_recv() {
                        text = newer;
                    }
                    let _ = params.put(LEARNED_PARAM, text.as_bytes());
                }
            })?;
        Ok(Self { sender })
    }

    pub fn save(&self, text: &str) {
        let _ = self.sender.send(text.to_owned());
    }
}

/// The controller selected now (re-read at every sync). A read error reads as
/// the Rust default, like every other setting: one bad Param must not stop the
/// controller from starting.
pub fn control_mode(params: &mut impl Parameters) -> ControlMode {
    let text = params.string(PARAM_KEY).unwrap_or(None);
    ControlMode::from_text(text.as_deref().unwrap_or("1"))
}

/// The model key the low-speed learner belongs to: the model that produces the
/// path `controlsd` follows, never the torque model (`NNFFModelName`):
///   * the JetLink engine's model (`JetlinkValidation` JSON `model_sha256`,
///     the identity the phone validated) while the model comes over JetLink
///     (`JetlinkMode` 1 or 2);
///   * else the internal driving model drivingd runs
///     (`InternalDrivingModelStatus` JSON `running`);
///   * else `default`.
///
/// `LaneCentering::set_model` starts a learner from 0 when this key changes, so
/// what was learned under one driving model is never restored under another.
pub fn model_key(params: &mut impl Parameters) -> Result<String, Error> {
    fn field(raw: Option<String>, name: &str) -> Option<String> {
        let value: serde_json::Value = serde_json::from_str(raw?.trim()).ok()?;
        let text = value.get(name)?.as_str()?.trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
    let jetlink = params.integer_or("JetlinkMode", 0).unwrap_or(0) > 0;
    if jetlink {
        if let Some(sha) = field(params.string("JetlinkValidation")?, "model_sha256") {
            return Ok(format!(
                "jetlink:{}",
                sha.chars().take(16).collect::<String>()
            ));
        }
    }
    if let Some(running) = field(params.string("InternalDrivingModelStatus")?, "running") {
        return Ok(format!("internal:{running}"));
    }
    Ok("default".to_owned())
}

pub struct Kova {
    lane: LaneCentering,
    /// None on a test double (it writes through `put_string`) or when the
    /// worker could not start.
    writer: Option<LearnedWriter>,
    learn_reset_seen: Option<String>,
}

impl Kova {
    /// `None` in Rust mode (the default): nothing of KovaPilot runs.
    pub fn new(config: &Config, params: &mut impl Parameters) -> Result<Option<Self>, Error> {
        if !control_mode(params).is_kova() {
            return Ok(None);
        }
        // The two switches of this half, read once like ControlMode.
        let centering = params.boolean_or(CENTERING_SWITCH, true)?;
        let low = params.boolean_or(LOW_SPEED_SWITCH, true)?;
        let key = model_key(params)?;
        let mut lane = LaneCentering::new(0.01);
        lane.set_model(&config.fingerprint, &key);
        lane.set_centering_on(centering);
        lane.set_low(low);
        if low {
            if let Some(text) = params.string(LEARNED_PARAM)? {
                lane.restore_learned(&text);
            }
        }
        let writer = params.learned_writer();
        let learn_reset_seen = params.string(LEARN_RESET)?;
        Ok(Some(Self {
            lane,
            writer,
            learn_reset_seen,
        }))
    }

    /// Poll the dedicated low-speed reset, independently of speed/engagement.
    /// Record the token after the in-memory reset and persistence submission.
    /// Disk completion is asynchronous; this is not a durable acknowledgement.
    fn sync_learn_reset(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        let token = params.string(LEARN_RESET)?;
        if token != self.learn_reset_seen {
            if token.is_some() {
                self.reset_learned(params)?;
            }
            self.learn_reset_seen = token;
        }
        Ok(())
    }

    /// The curvature to add to the model's this frame.
    pub fn update(
        &mut self,
        input: &Inputs,
        lateral: bool,
        params: &mut impl Parameters,
    ) -> Result<f64, Error> {
        let model = &input.model;
        let cs = &input.car;
        let shape_ok = model.lane_x.len() == 33
            && model.left_y.len() == 33
            && model.right_y.len() == 33
            && model.path_x.len() == 33
            && model.path_y.len() == 33;
        self.lane.set_shape_ok(shape_ok);
        let desire: f64 = model.desire.iter().skip(1).take(4).sum();
        let correction = self.lane.step(&CenteringInputs {
            lat_active: lateral,
            speed: cs.speed,
            steering_pressed: cs.steering_pressed,
            driver_blinker: cs.blinker,
            lane_change: model.lane_change,
            auto_lane_change: false,
            returning: false,
            nav_turn_signal: false,
            desire,
            model_curvature: model.desired_curvature,
            lane_x: &model.lane_x,
            left_y: &model.left_y,
            right_y: &model.right_y,
            left_prob: model.left_prob,
            right_prob: model.right_prob,
            path_x: &model.path_x,
            path_y: &model.path_y,
            shape_ok,
        });
        let pending = self.lane.take_pending_save();
        self.persist(pending, params)?;
        Ok(correction)
    }

    /// Steering off (or lane-line / MEB mode): saves what the learner has now
    /// — KovaPilot's save on release, which the plain `reset` would skip — and
    /// resets the centring. The learned values stay.
    pub fn release(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        let pending = self.lane.store_tick(false);
        self.persist(pending, params)?;
        self.lane.reset();
        Ok(())
    }

    /// Steering off without a save, for callers that only reset.
    pub fn reset(&mut self) {
        self.lane.reset();
    }

    /// `SteeringLearnReset`: forget the learned low-speed centring shifts and
    /// write the zeroed record back, so a queued older save cannot win.
    pub fn reset_learned(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        self.lane.clear_learned();
        let text = self.lane.learned_json();
        self.persist(text, params)
    }

    fn persist(&mut self, text: Option<String>, params: &mut impl Parameters) -> Result<(), Error> {
        if let Some(text) = text {
            match &self.writer {
                Some(writer) => writer.save(&text),
                None => params.put_string(LEARNED_PARAM, &text)?,
            }
        }
        Ok(())
    }

    pub fn state_name(&self) -> &'static str {
        self.lane.state.name()
    }

    /// `KovaLaneCentering` as applied at this start.
    pub fn centering_on(&self) -> bool {
        self.lane.centering_on()
    }

    /// `KovaLowSpeedCentering` as applied at this start.
    pub fn low_on(&self) -> bool {
        self.lane.low_active()
    }
}

/// Swaps the per-mode settings (`ControlModeProfiles`) when `mode` differs
/// from the mode whose profile is currently applied: the leaving mode's managed
/// keys are snapshotted into its map, the entering mode's saved profile (or
/// its defaults) is written, and the marker moves to `mode`. The first start
/// only records the mode in force and leaves every setting untouched. Returns
/// Ok(true) when a swap happened.
fn sync_profile(mode: ControlMode, params: &mut impl Parameters) -> Result<bool, Error> {
    let stored = params.string(profile::PROFILE_KEY)?;
    let swap = profile::swap(stored.as_deref(), mode, |key| {
        params.string(key).ok().flatten()
    });
    for (key, value) in &swap.writes {
        params.put_string(key, value)?;
    }
    if swap.write_record {
        params.put_string(profile::PROFILE_KEY, &swap.record)?;
    }
    Ok(swap.switched)
}

/// Re-reads `ControlMode` and the two switches. Called every 20 frames
/// (0.2 s) regardless of the cruise or the car's speed, so a change applies at
/// once. On a `ControlMode` change the mode settings profile is swapped first
/// (`sync_profile`). Before a switch the running Kova instance saves what its
/// learner has (KovaPilot's release save). Returns Ok(true) when the controller
/// was replaced (`Some(Kova)` <-> `None`, or a changed switch set).
pub fn sync_mode(
    current: &mut Option<Kova>,
    config: &Config,
    params: &mut impl Parameters,
) -> Result<bool, Error> {
    if let Some(kova) = current.as_mut() {
        kova.sync_learn_reset(params)?;
    }
    let mode = control_mode(params);
    sync_profile(mode, params)?;
    let desired = if mode.is_kova() {
        Some((
            params.boolean_or(CENTERING_SWITCH, true)?,
            params.boolean_or(LOW_SPEED_SWITCH, true)?,
        ))
    } else {
        None
    };
    let applied = current
        .as_ref()
        .map(|kova| (kova.centering_on(), kova.low_on()));
    if desired == applied {
        return Ok(false);
    }
    if let Some(kova) = current.as_mut() {
        kova.release(params)?;
    }
    *current = Kova::new(config, params)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Tuning};
    use openpilot_kova_control::centering::State;
    use std::collections::HashMap;

    struct Fake {
        values: HashMap<&'static str, String>,
        saved: Option<String>,
    }
    impl Fake {
        fn new(mode: &str) -> Self {
            let mut values = HashMap::new();
            values.insert(PARAM_KEY, mode.to_owned());
            Self {
                values,
                saved: None,
            }
        }
        fn set(mut self, key: &'static str, value: &str) -> Self {
            self.values.insert(key, value.to_owned());
            self
        }
    }
    impl Parameters for Fake {
        fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
            Ok(0)
        }
        fn integer_or(&mut self, key: &'static str, default: i32) -> Result<i32, Error> {
            Ok(self
                .values
                .get(key)
                .and_then(|value| value.parse().ok())
                .unwrap_or(default))
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn boolean(&mut self, key: &'static str) -> Result<bool, Error> {
            Ok(self.values.get(key).map(String::as_str) == Some("1"))
        }
        fn string(&mut self, key: &'static str) -> Result<Option<String>, Error> {
            Ok(self
                .values
                .get(key)
                .cloned()
                .filter(|value| !value.is_empty()))
        }
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
        fn put_string(&mut self, key: &'static str, value: &str) -> Result<(), Error> {
            if key == LEARNED_PARAM {
                self.saved = Some(value.to_owned());
            }
            self.values.insert(key, value.to_owned());
            Ok(())
        }
    }

    fn config() -> Config {
        Config {
            fingerprint: "KIA_K9".into(),
            brand: "hyundai".into(),
            flags: 0,
            ext_flags: 0,
            passive: false,
            firmware: String::new(),
            physical: openpilot_control_policy::vehicle::Physical {
                mass: 0.,
                inertia: 0.,
                wheelbase: 0.,
                center_front: 0.,
                rear_ratio: 0.,
                stiffness_front: 0.,
                stiffness_rear: 0.,
                steer_ratio: 0.,
            },
            angle: false,
            tuning: Tuning::Other,
            long_gains: openpilot_control_policy::pid::Gains::constants(0., 0., 0.),
            min_steer_speed: 0.,
            standstill_steering: false,
            saturation_time: 0.,
            starting_state: false,
            starting_speed: 0.,
            stop_accel: 0.,
            start_accel: 0.,
            stop_rate: 0.,
            openpilot_long: false,
            pcm_cruise: false,
            steer_delay: 0.,
            bus_offset: 0,
        }
    }

    fn fast_input() -> Inputs {
        let xs: Vec<f64> = (0..33)
            .map(|i| 192. * (i as f64 / 32.) * (i as f64 / 32.))
            .collect();
        let mut input = Inputs::default();
        input.car.speed = 70. / 3.6;
        input.model.desired_curvature = 0.;
        input.model.lane_x = xs.clone();
        input.model.left_y = xs.iter().map(|_| 0.19 - 1.75).collect();
        input.model.right_y = xs.iter().map(|_| 0.19 + 1.75).collect();
        input.model.path_x = xs.clone();
        input.model.path_y = xs.iter().map(|_| 0.).collect();
        input.model.left_prob = 0.9;
        input.model.right_prob = 0.9;
        input
    }

    #[test]
    fn low_speed_reset_is_live_and_does_not_replace_the_controller() {
        let mut params = Fake::new("2");
        let mut current = Kova::new(&config(), &mut params).unwrap();
        params.values.insert(LEARN_RESET, "request-1".to_owned());
        assert!(!sync_mode(&mut current, &config(), &mut params).unwrap());
        assert!(params.saved.is_some(), "reset must persist a zero record");
        assert_eq!(
            current.as_ref().unwrap().learn_reset_seen.as_deref(),
            Some("request-1")
        );
        params.saved = None;
        assert!(!sync_mode(&mut current, &config(), &mut params).unwrap());
        assert!(params.saved.is_none(), "same request must not reset twice");
        params.values.insert(LEARN_RESET, "request-2".to_owned());
        sync_mode(&mut current, &config(), &mut params).unwrap();
        assert!(
            params.saved.is_some(),
            "a second reset must not need a new drive"
        );
        assert!(openpilot_params::metadata(LEARN_RESET).is_some());
        assert!(profile::BLACKLIST.contains(&LEARN_RESET));
    }

    #[test]
    fn the_control_mode_parameter_is_registered_and_defaults_to_rust() {
        assert!(openpilot_params::metadata(PARAM_KEY).is_some());
        assert!(openpilot_params::metadata(LEARNED_PARAM).is_some());
        assert_eq!(
            openpilot_params::metadata(PARAM_KEY).unwrap().default,
            Some("1")
        );
        let mut params = Fake::new("1");
        assert_eq!(control_mode(&mut params), ControlMode::Rust);
        assert!(Kova::new(&config(), &mut params).unwrap().is_none());
        let mut params = Fake::new("2");
        assert_eq!(control_mode(&mut params), ControlMode::Kova);
        assert!(Kova::new(&config(), &mut params).unwrap().is_some());
    }

    #[test]
    fn a_loose_or_corrupt_control_mode_reads_as_rust_like_the_web_shows_it() {
        for text in ["2.0", "2junk", "02", "", "bogus"] {
            let mut params = Fake::new(text);
            assert_eq!(control_mode(&mut params), ControlMode::Rust, "{text}");
            assert!(
                Kova::new(&config(), &mut params).unwrap().is_none(),
                "{text}"
            );
        }
        // A missing key is the Rust default too.
        let mut params = Fake {
            values: HashMap::new(),
            saved: None,
        };
        assert_eq!(control_mode(&mut params), ControlMode::Rust);
    }

    #[test]
    fn kova_mode_centres_the_lane_and_rust_mode_never_runs() {
        let input = fast_input();
        let mut params = Fake::new("2");
        let mut kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        let mut last = 0.;
        for _ in 0..300 {
            last = kova.update(&input, true, &mut params).unwrap();
        }
        assert!(last > 0., "{last}");
        assert_eq!(kova.state_name(), "active");
        // steering off resets the centring
        assert_eq!(kova.update(&input, false, &mut params).unwrap(), 0.);
        kova.release(&mut params).unwrap();
        assert_eq!(kova.state_name(), "idle");

        // Rust mode: no Kova object at all.
        let mut rust = Fake::new("1");
        assert!(Kova::new(&config(), &mut rust).unwrap().is_none());
        assert_eq!(State::Off.name(), "off");
    }

    #[test]
    fn the_two_switches_are_read_at_start_and_off_keeps_only_the_other_half() {
        // Both default on: a missing key reads on.
        let mut params = Fake::new("2");
        let kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        assert!(kova.centering_on());
        assert!(kova.low_on());
        assert!(openpilot_params::metadata(CENTERING_SWITCH).is_some());
        assert_eq!(
            openpilot_params::metadata(CENTERING_SWITCH)
                .unwrap()
                .default,
            Some("1")
        );
        assert_eq!(
            openpilot_params::metadata(LOW_SPEED_SWITCH)
                .unwrap()
                .default,
            Some("1")
        );

        // 차로 가운데 보정 off: above 30 km/h contributes nothing, the learner
        // stays on.
        let input = fast_input();
        let mut params = Fake::new("2").set(CENTERING_SWITCH, "0");
        let mut kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        assert!(!kova.centering_on());
        assert!(kova.low_on());
        let mut last = 0.;
        for _ in 0..300 {
            last = kova.update(&input, true, &mut params).unwrap();
        }
        assert_eq!(last, 0.);

        // 저속 가운데 맞춤 off: only the above 30 km/h centring runs.
        let mut params = Fake::new("2").set(LOW_SPEED_SWITCH, "0");
        let mut kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        assert!(kova.centering_on());
        assert!(!kova.low_on());
        let mut last = 0.;
        for _ in 0..300 {
            last = kova.update(&input, true, &mut params).unwrap();
        }
        assert!(last > 0., "{last}");
    }

    #[test]
    fn the_learned_key_is_the_driving_model_not_the_torque_model() {
        // The torque model name is never the key.
        let mut params = Fake::new("2").set("NNFFModelName", "k9-torque");
        assert_eq!(model_key(&mut params).unwrap(), "default");

        // drivingd's running internal model.
        let mut params = Fake::new("2").set(
            "InternalDrivingModelStatus",
            r#"{"selected":"popv2","running":"popv2","error":null}"#,
        );
        assert_eq!(model_key(&mut params).unwrap(), "internal:popv2");

        // Over JetLink the validated engine model wins (the same car can run a
        // different Jetson model).
        let mut params = Fake::new("2")
            .set("JetlinkMode", "2")
            .set(
                "JetlinkValidation",
                r#"{"model_sha256":"0123456789abcdef0123","identity":{}}"#,
            )
            .set("InternalDrivingModelStatus", r#"{"running":"cd210"}"#);
        assert_eq!(model_key(&mut params).unwrap(), "jetlink:0123456789abcdef");
        // Without a validation record the internal model is the best identity.
        let mut params = Fake::new("2")
            .set("JetlinkMode", "2")
            .set("InternalDrivingModelStatus", r#"{"running":"cd210"}"#);
        assert_eq!(model_key(&mut params).unwrap(), "internal:cd210");
        // A broken status never fails the start.
        let mut params = Fake::new("2").set("InternalDrivingModelStatus", "not json");
        assert_eq!(model_key(&mut params).unwrap(), "default");
    }

    #[test]
    fn a_learned_record_of_another_driving_model_is_not_restored() {
        let record = r#"{"version":1,"carFingerprint":"KIA_K9","modelKey":"internal:cd210","s":[0.1,0.2,0.3],"n":[1,1,1]}"#;
        let mut same = Fake::new("2")
            .set("InternalDrivingModelStatus", r#"{"running":"cd210"}"#)
            .set(LEARNED_PARAM, record);
        let kova = Kova::new(&config(), &mut same).unwrap().unwrap();
        assert_ne!(kova.lane.learner().s(), [0.; 3]);
        let mut other = Fake::new("2")
            .set("InternalDrivingModelStatus", r#"{"running":"popv2"}"#)
            .set(LEARNED_PARAM, record);
        let kova = Kova::new(&config(), &mut other).unwrap().unwrap();
        assert_eq!(kova.lane.learner().s(), [0.; 3]);
    }

    #[test]
    fn steering_release_saves_what_the_learner_has() {
        // Slow straight lane, centre 0.2 m left of the car: the learner shifts.
        let xs: Vec<f64> = (0..33)
            .map(|i| 192. * (i as f64 / 32.) * (i as f64 / 32.))
            .collect();
        let mut input = Inputs::default();
        input.car.speed = 20. / 3.6;
        input.model.lane_x = xs.clone();
        input.model.left_y = xs.iter().map(|_| -0.2 - 1.75).collect();
        input.model.right_y = xs.iter().map(|_| -0.2 + 1.75).collect();
        input.model.path_x = xs.clone();
        input.model.path_y = xs.iter().map(|_| 0.).collect();
        input.model.left_prob = 0.9;
        input.model.right_prob = 0.9;

        let mut params = Fake::new("2");
        let mut kova = Kova::new(&config(), &mut params).unwrap().unwrap();
        for _ in 0..(100 * 20) {
            kova.update(&input, true, &mut params).unwrap();
        }
        // The release must save even though the 60 s save tick is not due.
        params.saved = None;
        kova.release(&mut params).unwrap();
        let saved = params.saved.clone().expect("saved on release");
        assert!(saved.contains("KIA_K9"), "{saved}");
        assert!(saved.contains("\"s\""), "{saved}");
        // And after the release the centring is idle, the values kept.
        assert_eq!(kova.state_name(), "idle");
        assert_ne!(kova.lane.learner().s(), [0.; 3]);
    }

    #[test]
    fn the_control_mode_and_switches_switch_at_once_without_waiting_for_a_stop() {
        let config = config();
        let mut params = Fake::new("1");
        let mut kova = Kova::new(&config, &mut params).unwrap();
        assert!(kova.is_none());
        // First sync only records the current mode's profile marker.
        assert!(!sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(kova.is_none());
        // The web writes Kova: the very next sync switches, no stop needed.
        params.values.insert(PARAM_KEY, "2".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(kova.is_some());
        assert!(!sync_mode(&mut kova, &config, &mut params).unwrap());
        // A sub-switch change applies at once and reinitialises.
        params.values.insert(CENTERING_SWITCH, "0".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(!kova.as_ref().unwrap().centering_on());
        // Back to Rust: dropped at once (release ran first).
        params.values.insert(PARAM_KEY, "1".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(kova.is_none());
        // A loose text is the Rust default the web page shows.
        params.values.insert(PARAM_KEY, "2junk".into());
        assert!(!sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(kova.is_none());
    }

    #[test]
    fn a_control_mode_switch_swaps_the_mode_settings_profile() {
        let config = config();
        assert!(openpilot_params::metadata(profile::PROFILE_KEY).is_some());
        // First start in Rust with the driver's own values: only the marker is
        // written, no value is touched.
        let mut params = Fake::new("1")
            .set("LanelessCentering", "120")
            .set("StopGoStartStrength", "3");
        let mut kova = Kova::new(&config, &mut params).unwrap();
        assert!(!sync_mode(&mut kova, &config, &mut params).unwrap());
        assert_eq!(
            params.values.get("LanelessCentering").map(String::as_str),
            Some("120")
        );
        assert_eq!(
            params.values.get("StopGoStartStrength").map(String::as_str),
            Some("3")
        );
        assert!(params.values[profile::PROFILE_KEY].contains("\"applied\":1"));

        // Rust -> Kova: Kova defaults applied, Rust values kept untouched.
        params.values.insert(PARAM_KEY, "2".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        for (key, expected) in [
            ("KovaLaneCentering", "1"),
            ("KovaLowSpeedCentering", "1"),
            ("KovaCurveSlowdown", "1"),
            ("KovaApproachSlowdown", "0"),
            ("KovaLaunchProfile", "0"),
            ("StopGoLongAssist", "2"),
        ] {
            assert_eq!(
                params.values.get(key).map(String::as_str),
                Some(expected),
                "{key}"
            );
        }
        assert_eq!(
            params.values.get("LanelessCentering").map(String::as_str),
            Some("120")
        );
        assert_eq!(
            params.values.get("StopGoStartStrength").map(String::as_str),
            Some("3")
        );

        // The driver turns one Kova switch off by hand; the same mode never
        // rewrites the profile.
        params.values.insert("KovaLaneCentering", "0".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(!kova.as_ref().unwrap().centering_on());

        // Kova -> Rust: the edited Kova value is snapshotted, and the driver's
        // Rust values come back exactly.
        params.values.insert(PARAM_KEY, "1".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert!(kova.is_none());
        assert_eq!(
            params.values.get("LanelessCentering").map(String::as_str),
            Some("120")
        );
        assert_eq!(
            params.values.get("StopGoStartStrength").map(String::as_str),
            Some("3")
        );
        assert!(params.values[profile::PROFILE_KEY].contains("\"applied\":1"));

        // Rust -> Kova again: the edited Kova value comes back, not the default.
        params.values.insert(PARAM_KEY, "2".into());
        assert!(sync_mode(&mut kova, &config, &mut params).unwrap());
        assert_eq!(
            params.values.get("KovaLaneCentering").map(String::as_str),
            Some("0")
        );
        assert!(!kova.as_ref().unwrap().centering_on());
    }
}
