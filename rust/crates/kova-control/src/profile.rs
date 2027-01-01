//! Per-control-mode settings profiles (`ControlModeProfiles` Param).
//!
//! Switching `ControlMode` (`1` Rust, `2` Kova) swaps **every driving and
//! control setting** so each controller keeps its own complete set of values
//! (the whole `openpilot/selfdrive/carrot_settings.json` catalogue except the
//! system/device/hardware/learned/action keys listed in [`BLACKLIST`]):
//!
//! ```json
//! {"applied": 2, "kova": {"StopDistanceCarrot": "500", ...}, "rust": {"StopDistanceCarrot": "600", ...}}
//! ```
//!
//! * `applied` is the `ControlMode` (`1` Rust, `2` Kova) whose settings are
//!   currently in Params.
//! * First start (no marker, or an unreadable record): the record is created
//!   with `applied` = the current `ControlMode` and **no setting is touched**,
//!   so values the driver already has are never overwritten.
//! * When `ControlMode` differs from `applied`:
//!   1. The leaving mode's every managed key in [`ALL_PROFILE_KEYS`] that has
//!      a value is snapshotted from Params into its map (absent or empty keys
//!      are left out, never stored as `""`).
//!   2. The entering mode's saved map is restored verbatim. If that map is
//!      still empty (the first switch into this mode), the current common
//!      values stay and only the mode's recommended defaults ([`KOVA_DEFAULTS`]
//!      / [`RUST_DEFAULTS`]) are overridden.
//!   3. `applied` is set to the new mode.
//! * Only keys whose value actually changes are written (`writes`), so a swap
//!   where both profiles agree writes nothing and never stalls the 100 Hz
//!   control loop on unnecessary `fsync`s.
//!
//! This module is pure: the caller reads the current values, applies `writes`
//! through its Params and stores `record` when `write_record` is set.

use crate::ControlMode;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Param key holding the profile record (PERSISTENT, JSON).
pub const PROFILE_KEY: &str = "ControlModeProfiles";

/// Every setting key that is saved and restored per control mode.
///
/// Built from the `params` list of `openpilot/selfdrive/carrot_settings.json`
/// in file order, minus [`BLACKLIST`], plus the five Kova switches that live
/// on the 당근웹 도구 page rather than in `carrot_settings.json`.
/// `all_profile_keys_cover_carrot_settings_minus_blacklist` keeps this list in
/// lockstep with both files.
pub const ALL_PROFILE_KEYS: [&str; 233] = [
    "PathOffset",
    "CameraYawTrimDeg",
    "NNFF",
    "LateralTorqueCustom",
    "LateralTorqueAccelFactor",
    "LateralTorqueFriction",
    "LateralTorqueKpV",
    "LateralTorqueKiV",
    "LateralTorqueKf",
    "LateralTorqueKd",
    "LateralPifApply",
    "LatMpcPathCost",
    "LatMpcMotionCost",
    "LatMpcAccelCost",
    "LatMpcJerkCost",
    "LatMpcSteeringRateCost",
    "LatMpcInputOffset",
    "CustomSteerMax",
    "CustomSteerDeltaUp",
    "CustomSteerDeltaDown",
    "CustomSteerDeltaUpLC",
    "CustomSteerDeltaDownLC",
    "SteerActuatorDelay",
    "CenterToFrontRatio",
    "LatSmoothSec",
    "LatSuspendAngleDeg",
    "CruiseOnDist",
    "CruiseEcoControl",
    "CruiseCoastingPercent",
    "CarrotCruiseMode",
    "ParallaxLaneAssist",
    "CarrotCruiseDecel",
    "CarrotCruiseAtcDecel",
    "CustomSR",
    "SteerRatioRate",
    "CruiseMaxVals0",
    "CruiseMaxVals1",
    "CruiseMaxVals2",
    "CruiseMaxVals3",
    "CruiseMaxVals4",
    "CruiseMaxVals5",
    "CruiseMaxVals6",
    "StopDistanceCarrot",
    "AChangeCostStarting",
    "TrafficStopDistanceAdjust",
    "LongTuningKpV",
    "LongTuningKf",
    "LongTuningKiV",
    "LongActuatorDelay",
    "VEgoStopping",
    "AutoCurveSpeedFactor",
    "VehicleNaviCurveControl",
    "VehicleNaviCurveMppControl",
    "VehicleNaviRampCurveControl",
    "VehicleNaviCurveSpeedFactor",
    "VehicleNaviCurveCtrlEnd",
    "VehicleNaviJunctionAssist",
    "AutoTurnControl",
    "ManualLaneChangeIndicator",
    "ManualTurnIndicator",
    "ModelDesireIndicator",
    "ModelPathIndicator",
    "AutoTurnControlRightLaneChange",
    "AutoTurnControlSpeedTurn",
    "AutoTurnControlTurnEnd",
    "AutoTurnMapChange",
    "MapCarHeading",
    "NavModelCommand",
    "JetlinkJoinDriving",
    "CruiseButtonMode",
    "ModeLimiterSync",
    "CancelButtonMode",
    "LfaButtonMode",
    "CruiseSpeedUnit",
    "CruiseButtonLongDelay",
    "CruiseSpeedUnitBasic",
    "CruiseSpeed1",
    "CruiseSpeed2",
    "CruiseSpeed3",
    "CruiseSpeed4",
    "CruiseSpeed5",
    "PaddleMode",
    "AutoCruiseControl",
    "SoftHoldOnCancel",
    "AutoGasTokSpeed",
    "AutoGasCancelSpeed",
    "AutoEngage",
    "AlwaysLateral",
    "AlwaysLateralMinSpeed",
    "DisableMinSteerSpeed",
    "DriverMonitoringEnabled",
    "DriverMonitoringMode",
    "CarrotVisionEnabled",
    "MuteDoor",
    "MuteSeatbelt",
    "AutoSpeedUptoRoadSpeedLimit",
    "AutoRoadSpeedAdjust",
    "AutoGasSyncSpeed",
    "ApplyModelSpeed",
    "ShowDebugUI",
    "ShowTpms",
    "ShowPathEnd",
    "ShowDateTime",
    "ShowDeviceState",
    "ShowLaneInfo",
    "ShowRadarInfo",
    "CarrotTireTrajectory",
    "ShowPathMode",
    "ShowPathColor",
    "ShowPathColorCruiseOff",
    "ShowPathModeLane",
    "ShowPathColorLane",
    "ShowPlotMode",
    "ShowNavMap",
    "UseLaneLineSpeed",
    "UseLaneLineCurveSpeed",
    "AdjustLaneOffset",
    "LanelessCentering",
    "LanelessCenteringAuto",
    "JetlinkLaneChangeBoost",
    "PocketLaneHold",
    "TurnCurvGain",
    "CurveCurvGain",
    "K9LatLimitUp",
    "K9HighTorqueNonlinearLaf",
    "LaneChangeNeedTorque",
    "AutoBlinkerControl",
    "BlinkerLatchedTurn",
    "LaneChangeLeverWait",
    "LaneChangeDelay",
    "LaneChangeBsd",
    "AtcLaneChangeNoBsd",
    "AtcLaneCount",
    "AtcLaneChangeTime",
    "AtcTurnPointShift",
    "AtcMerge",
    "AtcGapSeek",
    "UseHiPass",
    "ShareData",
    "OnnxComputeMode",
    "OnnxBsdEnabled",
    "OnnxLaneThreshold",
    "OnnxLaneIntervalMs",
    "OnnxBsdThreshold",
    "OnnxBsdSmoothingMs",
    "OnnxBsdIntervalMs",
    "LaneLineCheck",
    "NooLaneLineGuard",
    "HapticFeedbackWhenSpeedCamera",
    "MaxAngleFrames",
    "NaviLimitDisplay",
    "EnableRadarTracks",
    "RadarTrackFlip",
    "RadarCutInLoadShed",
    "EnableCornerRadar",
    "SoundLanguageSetting",
    "SoundVolumeAdjust",
    "SoundVolumeAdjustEngage",
    "CruiseGapLevels",
    "TFollowGap1",
    "TFollowGap2",
    "TFollowGap3",
    "TFollowGap4",
    "LeadAccelResponse",
    "LeadAccelResponseTF1",
    "LeadAccelResponseTF2",
    "LeadAccelResponseTF3",
    "LeadAccelResponseTF4",
    "SpeedTFFactor",
    "DynamicTFollowLC",
    "TFollowDecelBoost",
    "StopGoLongAssist",
    "StopGoStopStrength",
    "StopGoStartStrength",
    "AutoCurveSpeedLowerLimit",
    "AutoCurveSpeedTurnLowerLimit",
    "StoppingAccel",
    "MyDrivingMode",
    "MyDrivingModeAuto",
    "LeadBrakeLights",
    "SignalAssistMode",
    "NooSignalStop",
    "ModelVSignalDecel",
    "NooLightVision",
    "TrafficLightDetectMode",
    "AutoNaviRearCameraHoldDistance",
    "AutoNaviSpeedCtrlEnd",
    "AutoNaviSpeedCtrlMode",
    "VehicleNaviCanControl",
    "VehicleNaviSchoolZoneControl",
    "VehicleNaviDecelCancel",
    "VehicleNaviDecelCancelBox",
    "VehicleNaviDecelCancelMobileZone",
    "VehicleNaviDecelCancelBump",
    "VehicleNaviDecelCancelUnknown",
    "VehicleNaviDecelCancelEarlyWarning",
    "VehicleNaviSectionAvgControl",
    "VehicleSpeedCameraControlMode",
    "VehicleSpeedCameraDistanceTime",
    "AutoRoadSpeedLimitOffset",
    "AutoNaviSpeedBumpTime",
    "AutoNaviSpeedBumpSpeed",
    "AutoNaviSpeedBumpEndDistance",
    "AutoNaviSpeedDecelRate",
    "AutoNaviCountDownMode",
    "TurnSpeedControlMode",
    "MapTurnSpeedFactor",
    "AutoNaviSpeedSafetyFactor",
    "ShowCustomBrightness",
    "ShowModelView",
    "ShowCameraWithCluster",
    "ClusterHud",
    "ClusterHudMirror",
    "ClusterHudDebug",
    "JetsonHudFps",
    "ClusterHudBrightness",
    "ClusterHudOrientation",
    "ClusterHudEncoder",
    "ClusterHudTheme",
    "ClusterNaviMapTheme",
    "ClusterNaviMapType",
    "ClusterNaviMapFps",
    "ClusterHudScreenMode",
    "ClusterHudPanelLayout",
    "ClusterHudRadarInfo",
    "ClusterHudRadarDisplay",
    "ClusterHudRadarSourceColor",
    "ClusterHudCameraViewMode",
    "KovaLaneCentering",
    "KovaLowSpeedCentering",
    "KovaCurveSlowdown",
    "KovaApproachSlowdown",
    "KovaLaunchProfile",
];

/// Keys that are deliberately **not** managed per control mode.
///
/// * self / recursion: `ControlMode`, `ControlModeProfiles`
/// * system, device, network, security or unique values: `CarrotWebMode`,
///   `HotspotOnBoot`, `GithubSshKeys`, `DongleId`, `RecordRoadCam`,
///   `MaxTimeOffroadMin`, `UseWideCamera`, `SoftwareMenu`
/// * learned values and reset / button-test action triggers:
///   `LiveTorqueParameters`, `KovaLaneCenteringLearned`,
///   `LanelessCenteringLearned`, `SteeringLearnReset`, `CruiseButtonTest1..3`
/// * not PERSISTENT in `params_keys.h` (volatile test/view flags):
///   `CanfdBlinkerTest`, `ClassicCgwBlinkerTest`, `CanfdBlinkerKickTest`,
///   `CanfdBvmView`
/// * vehicle interface / attached hardware configuration (never mode
///   dependent, dangerous to rewrite on a switch): `SpeedFromPCM`,
///   `HyundaiCameraSCC`, `IsLdwsCar`, `HDPuse`, `CanfdHDA2`,
///   `HyundaiCanfdClusterDirectTx`, `ClassicCgwBlinker`, `CanfdBlinker*`
///   (persistent ones), `CanfdDebug`, `CanfdBvmAltTime`, `CanfdBvmReverse`,
///   `CommaPedalEnabled`, `HardwareC3xLite`, the six `Tesla*` flags and the
///   three `Ccnc*` cluster flags.
pub const BLACKLIST: [&str; 48] = [
    // self / recursion
    "ControlMode",
    "ControlModeProfiles",
    // system / device / network / security / unique
    "CarrotWebMode",
    "HotspotOnBoot",
    "GithubSshKeys",
    "DongleId",
    "RecordRoadCam",
    "MaxTimeOffroadMin",
    "UseWideCamera",
    "SoftwareMenu",
    // learned values, reset and button-test action triggers
    "LiveTorqueParameters",
    "KovaLaneCenteringLearned",
    "KovaLaneCenteringReset",
    "LanelessCenteringLearned",
    "SteeringLearnReset",
    "CruiseButtonTest1",
    "CruiseButtonTest2",
    "CruiseButtonTest3",
    // not PERSISTENT in params_keys.h (volatile test / view flags)
    "CanfdBlinkerTest",
    "ClassicCgwBlinkerTest",
    "CanfdBlinkerKickTest",
    "CanfdBvmView",
    // vehicle interface / attached hardware configuration
    "SpeedFromPCM",
    "HyundaiCameraSCC",
    "IsLdwsCar",
    "HDPuse",
    "CanfdHDA2",
    "HyundaiCanfdClusterDirectTx",
    "ClassicCgwBlinker",
    "CanfdBlinkerControl",
    "CanfdBlinkerKick",
    "CanfdBlinkerKickMode",
    "CanfdBlinkerKickNoLever",
    "CanfdBlinkerKickNoStock",
    "CanfdDebug",
    "CanfdBvmAltTime",
    "CanfdBvmReverse",
    "CommaPedalEnabled",
    "HardwareC3xLite",
    "TeslaAutoTurnSignals",
    "TeslaAutoSpeedLimit",
    "TeslaCanTrafficStop",
    "TeslaManualLaneSignals",
    "TeslaModelDesireSignals",
    "TeslaModelPathSignals",
    "CcncClusterDisplay",
    "CcncFrontRadarSide",
    "CcncTrafficBackground",
];

/// Kova defaults applied on the first switch into Kova (no saved Kova profile
/// yet). Every other managed key keeps its current common value.
pub const KOVA_DEFAULTS: [(&str, &str); 6] = [
    ("KovaLaneCentering", "1"),
    ("KovaLowSpeedCentering", "1"),
    ("KovaCurveSlowdown", "1"),
    ("KovaApproachSlowdown", "0"),
    ("KovaLaunchProfile", "0"),
    ("StopGoLongAssist", "2"),
];

/// Rust defaults applied on the first switch into Rust (no saved Rust profile
/// yet). Every other managed key keeps its current common value.
pub const RUST_DEFAULTS: [(&str, &str); 5] = [
    ("LanelessCentering", "150"),
    ("LanelessCenteringAuto", "0"),
    ("JetlinkLaneChangeBoost", "150"),
    ("StopGoLongAssist", "2"),
    ("StopGoStartStrength", "5"),
];

/// The mode a profile belongs to (the same numbers as `ControlMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Rust,
    Kova,
}

impl Mode {
    pub fn from_control_mode(mode: ControlMode) -> Self {
        match mode {
            ControlMode::Rust => Self::Rust,
            ControlMode::Kova => Self::Kova,
        }
    }

    fn from_param(value: i64) -> Option<Self> {
        match value {
            crate::CONTROL_MODE_RUST => Some(Self::Rust),
            crate::CONTROL_MODE_KOVA => Some(Self::Kova),
            _ => None,
        }
    }

    pub fn as_param(self) -> i64 {
        match self {
            Self::Rust => crate::CONTROL_MODE_RUST,
            Self::Kova => crate::CONTROL_MODE_KOVA,
        }
    }

    /// The JSON map name of this mode's profile.
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Kova => "kova",
        }
    }

    pub fn keys(self) -> &'static [&'static str] {
        &ALL_PROFILE_KEYS
    }

    pub fn defaults(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Rust => &RUST_DEFAULTS,
            Self::Kova => &KOVA_DEFAULTS,
        }
    }

    /// The default the mode's profile uses for one of its managed keys.
    pub fn default_for(self, key: &str) -> Option<&'static str> {
        self.defaults()
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
    }
}

/// What a control-mode sync should do to Params.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Swap {
    /// True when `ControlMode` differed from the stored `applied` marker and
    /// the entering mode's profile was written.
    pub switched: bool,
    /// True when `record` must be stored in `ControlModeProfiles` (first
    /// start, or a mode switch).
    pub write_record: bool,
    /// The complete JSON value of `ControlModeProfiles`.
    pub record: String,
    /// Settings that actually change, in order (empty on first start, no
    /// change, or when every value already matches).
    pub writes: Vec<(&'static str, String)>,
}

/// The stored record: `applied` and each mode's saved values.
struct Record {
    applied: i64,
    rust: Map<String, Value>,
    kova: Map<String, Value>,
}

impl Record {
    fn map_mut(&mut self, mode: Mode) -> &mut Map<String, Value> {
        match mode {
            Mode::Rust => &mut self.rust,
            Mode::Kova => &mut self.kova,
        }
    }

    fn map(&self, mode: Mode) -> &Map<String, Value> {
        match mode {
            Mode::Rust => &self.rust,
            Mode::Kova => &self.kova,
        }
    }

    fn to_json(&self) -> String {
        let mut object = Map::new();
        object.insert("applied".to_owned(), Value::from(self.applied));
        object.insert("kova".to_owned(), Value::Object(self.kova.clone()));
        object.insert("rust".to_owned(), Value::Object(self.rust.clone()));
        Value::Object(object).to_string()
    }
}

/// Reads a stored record. `None` when there is no record or it cannot be
/// understood (no valid `applied`), which is treated as the first start.
fn parse(text: Option<&str>) -> Option<Record> {
    let value: Value = serde_json::from_str(text?.trim()).ok()?;
    let object = value.as_object()?;
    let applied = match object.get("applied")? {
        Value::Number(number) => number.as_i64()?,
        Value::String(text) => text.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    Mode::from_param(applied)?;
    let profile = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    Some(Record {
        applied,
        kova: profile("kova"),
        rust: profile("rust"),
    })
}

/// Text form of a stored profile value; `None` for anything that is not a
/// scalar (such keys are treated as absent, never written as `""`).
fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(if *flag {
            "1".to_owned()
        } else {
            "0".to_owned()
        }),
        _ => None,
    }
}

/// Plans the profile sync for `mode` (`ControlMode` as read now).
///
/// `stored` is the current text of `ControlModeProfiles`; `current` reads the
/// current text of a setting key from Params (`None` when absent).
pub fn swap(
    stored: Option<&str>,
    mode: ControlMode,
    mut current: impl FnMut(&'static str) -> Option<String>,
) -> Swap {
    let mode = Mode::from_control_mode(mode);
    let Some(mut record) = parse(stored) else {
        // First start: remember the mode in force only; never touch a value.
        let record = Record {
            applied: mode.as_param(),
            kova: Map::new(),
            rust: Map::new(),
        };
        return Swap {
            switched: false,
            write_record: true,
            record: record.to_json(),
            writes: Vec::new(),
        };
    };
    if record.applied == mode.as_param() {
        return Swap {
            switched: false,
            write_record: false,
            record: record.to_json(),
            writes: Vec::new(),
        };
    }
    let Some(old) = Mode::from_param(record.applied) else {
        // parse() only accepts 1 and 2, so this cannot happen.
        return Swap {
            switched: false,
            write_record: false,
            record: record.to_json(),
            writes: Vec::new(),
        };
    };
    // 1. Snapshot every managed key the leaving mode has right now. A key
    //    without a value (or an empty one) is left out of the map instead of
    //    stored as "", so a restore never writes an empty string.
    for key in ALL_PROFILE_KEYS {
        match current(key).filter(|value| !value.is_empty()) {
            Some(value) => {
                record
                    .map_mut(old)
                    .insert(key.to_owned(), Value::String(value));
            }
            None => {
                record.map_mut(old).remove(key);
            }
        }
    }
    // 2. Entering mode: restore its saved map verbatim, or on the first
    //    switch into it keep the common values and override only its defaults.
    let saved = record.map(mode).clone();
    let mut writes = Vec::new();
    if saved.is_empty() {
        for (key, default) in mode.defaults() {
            if current(key).as_deref() != Some(*default) {
                writes.push((*key, (*default).to_owned()));
            }
        }
    } else {
        for key in ALL_PROFILE_KEYS {
            let Some(value) = saved.get(key).and_then(value_text) else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            if current(key).as_deref() != Some(value.as_str()) {
                writes.push((key, value));
            }
        }
    }
    record.applied = mode.as_param();
    Swap {
        switched: true,
        write_record: true,
        record: record.to_json(),
        writes,
    }
}

/// Convenience for tests and callers holding a plain key/value map.
pub fn swap_map(
    stored: Option<&str>,
    mode: ControlMode,
    values: &HashMap<&'static str, String>,
) -> Swap {
    swap(stored, mode, |key| values.get(key).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ControlMode;
    use std::collections::BTreeSet;

    /// A minimal Params double: text values plus the stored record.
    #[derive(Default)]
    struct Store {
        values: HashMap<&'static str, String>,
    }

    impl Store {
        fn with(pairs: &[(&'static str, &str)]) -> Self {
            let mut values = HashMap::new();
            for (key, value) in pairs {
                values.insert(*key, (*value).to_owned());
            }
            Self { values }
        }

        fn get(&self, key: &'static str) -> Option<String> {
            self.values.get(key).cloned()
        }

        fn apply(&mut self, swap: &Swap) {
            for (key, value) in &swap.writes {
                self.values.insert(key, value.clone());
            }
            if swap.write_record {
                self.values.insert(PROFILE_KEY, swap.record.clone());
            }
        }

        fn sync(&mut self, mode: ControlMode) -> Swap {
            let stored = self.get(PROFILE_KEY);
            let swap = swap(stored.as_deref(), mode, |key| self.values.get(key).cloned());
            self.apply(&swap);
            swap
        }
    }

    #[test]
    fn first_start_only_records_the_current_mode_and_never_touches_values() {
        let mut store = Store::with(&[
            ("KovaLaneCentering", "0"),
            ("LanelessCentering", "120"),
            ("StopGoStartStrength", "7"),
            ("StopDistanceCarrot", "500"),
        ]);
        let before: Vec<_> = store.values.clone().into_iter().collect();
        let swap = store.sync(ControlMode::Rust);
        assert!(!swap.switched);
        assert!(swap.write_record);
        assert!(swap.writes.is_empty(), "{:?}", swap.writes);
        let record: Value = serde_json::from_str(&swap.record).unwrap();
        assert_eq!(record["applied"], 1);
        assert_eq!(record["kova"], serde_json::json!({}));
        assert_eq!(record["rust"], serde_json::json!({}));
        // Every user value is still exactly what it was.
        for (key, value) in before {
            if key != PROFILE_KEY {
                assert_eq!(store.get(key).as_deref(), Some(value.as_str()), "{key}");
            }
        }
        // Kova first start records 2 the same way.
        let mut kova = Store::with(&[("KovaApproachSlowdown", "1")]);
        let swap = kova.sync(ControlMode::Kova);
        assert!(!swap.switched && swap.write_record && swap.writes.is_empty());
        let record: Value = serde_json::from_str(&swap.record).unwrap();
        assert_eq!(record["applied"], 2);
        assert_eq!(kova.get("KovaApproachSlowdown").as_deref(), Some("1"));
    }

    #[test]
    fn the_same_mode_does_nothing() {
        let mut store = Store::with(&[("LanelessCentering", "120")]);
        let first = store.sync(ControlMode::Rust);
        assert!(first.write_record);
        let second = store.sync(ControlMode::Rust);
        assert!(!second.switched);
        assert!(
            !second.write_record,
            "no rewrite while the mode is unchanged"
        );
        assert!(second.writes.is_empty());
    }

    #[test]
    fn a_corrupt_or_incomplete_record_is_a_first_start() {
        for text in [
            "",
            "not json",
            "{}",
            "{\"applied\":3}",
            "{\"applied\":\"x\"}",
            "[]",
        ] {
            let mut values = Store::with(&[("KovaLaneCentering", "0")]).values;
            values.insert(PROFILE_KEY, text.to_owned());
            let mut store = Store { values };
            let swap = store.sync(ControlMode::Kova);
            assert!(!swap.switched, "{text}");
            assert!(swap.write_record, "{text}");
            assert!(swap.writes.is_empty(), "{text}");
            assert_eq!(
                store.get("KovaLaneCentering").as_deref(),
                Some("0"),
                "{text}"
            );
            let record: Value = serde_json::from_str(&swap.record).unwrap();
            assert_eq!(record["applied"], 2, "{text}");
        }
    }

    #[test]
    fn first_kova_to_rust_switch_keeps_common_values_and_applies_rust_defaults() {
        let mut store = Store::with(&[
            ("StopDistanceCarrot", "500"),
            ("TFollowGap1", "70"),
            ("CustomSteerMax", "409"),
            ("KovaLaneCentering", "1"),
        ]);
        store.sync(ControlMode::Kova);
        let swap = store.sync(ControlMode::Rust);
        assert!(swap.switched);
        // Current common values carry over untouched on the first switch.
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("500"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("70"));
        assert_eq!(store.get("CustomSteerMax").as_deref(), Some("409"));
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("1"));
        // Rust recommended defaults are overridden.
        for (key, expected) in [
            ("LanelessCentering", "150"),
            ("LanelessCenteringAuto", "0"),
            ("JetlinkLaneChangeBoost", "150"),
            ("StopGoLongAssist", "2"),
            ("StopGoStartStrength", "5"),
        ] {
            assert_eq!(store.get(key).as_deref(), Some(expected), "{key}");
            assert!(swap
                .writes
                .iter()
                .any(|(name, value)| *name == key && value == expected));
        }
        // Only the defaults that differed from the current value were written.
        let written: BTreeSet<_> = swap.writes.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            written,
            BTreeSet::from([
                "LanelessCentering",
                "LanelessCenteringAuto",
                "JetlinkLaneChangeBoost",
                "StopGoLongAssist",
                "StopGoStartStrength"
            ])
        );
        // The leaving Kova profile recorded every value Kova had.
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 1);
        assert_eq!(record["kova"]["StopDistanceCarrot"], "500");
        assert_eq!(record["kova"]["TFollowGap1"], "70");
        assert_eq!(record["kova"]["CustomSteerMax"], "409");
        assert_eq!(record["kova"]["KovaLaneCentering"], "1");
    }

    #[test]
    fn a_round_trip_restores_every_settings_value_of_each_mode() {
        let mut store = Store::with(&[
            ("StopDistanceCarrot", "500"),
            ("TFollowGap1", "70"),
            ("CustomSteerMax", "409"),
            ("KovaLaneCentering", "1"),
            ("KovaLowSpeedCentering", "1"),
            ("KovaCurveSlowdown", "1"),
            ("KovaApproachSlowdown", "0"),
            ("KovaLaunchProfile", "0"),
            ("StopGoLongAssist", "2"),
        ]);
        store.sync(ControlMode::Kova); // first start: marker only
        store.sync(ControlMode::Rust); // 2 -> 1: Kova snapshot, Rust defaults

        // The driver tunes Rust mode differently.
        for (key, value) in [
            ("StopDistanceCarrot", "600"),
            ("TFollowGap1", "110"),
            ("CustomSteerMax", "380"),
            ("LanelessCentering", "120"),
            ("LanelessCenteringAuto", "1"),
            ("JetlinkLaneChangeBoost", "90"),
            ("StopGoStartStrength", "3"),
            ("StopGoLongAssist", "1"),
        ] {
            store.values.insert(key, value.to_owned());
        }
        assert!(!store.sync(ControlMode::Rust).switched);

        // 1 -> 2: Rust is snapshotted and Kova's own values come back.
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched);
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("500"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("70"));
        assert_eq!(store.get("CustomSteerMax").as_deref(), Some("409"));
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("1"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("2"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 2);
        assert_eq!(record["rust"]["StopDistanceCarrot"], "600");
        assert_eq!(record["rust"]["TFollowGap1"], "110");
        assert_eq!(record["rust"]["CustomSteerMax"], "380");
        assert_eq!(record["rust"]["LanelessCentering"], "120");
        assert_eq!(record["rust"]["StopGoLongAssist"], "1");
        assert_eq!(record["rust"]["StopGoStartStrength"], "3");

        // The driver edits a Kova switch in Kova mode.
        store.values.insert("KovaLaneCentering", "0".to_owned());
        store.values.insert("KovaLaunchProfile", "1".to_owned());
        assert!(!store.sync(ControlMode::Kova).write_record);

        // 2 -> 1: every Rust value returns exactly, including the Kova switch
        // value that was present while in Rust.
        let swap = store.sync(ControlMode::Rust);
        assert!(swap.switched);
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("600"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("110"));
        assert_eq!(store.get("CustomSteerMax").as_deref(), Some("380"));
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("120"));
        assert_eq!(store.get("LanelessCenteringAuto").as_deref(), Some("1"));
        assert_eq!(store.get("JetlinkLaneChangeBoost").as_deref(), Some("90"));
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("3"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("1"));
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("1"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 1);
        assert_eq!(record["kova"]["KovaLaneCentering"], "0");
        assert_eq!(record["kova"]["KovaLaunchProfile"], "1");
        assert_eq!(record["kova"]["StopDistanceCarrot"], "500");

        // 1 -> 2 again: the edited Kova values come back, 500/70/409 intact.
        assert!(store.sync(ControlMode::Kova).switched);
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("500"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("70"));
        assert_eq!(store.get("CustomSteerMax").as_deref(), Some("409"));
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("0"));
        assert_eq!(store.get("KovaLaunchProfile").as_deref(), Some("1"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("2"));

        // And one more 2 -> 1: Rust still holds 600/110/380.
        assert!(store.sync(ControlMode::Rust).switched);
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("600"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("110"));
        assert_eq!(store.get("CustomSteerMax").as_deref(), Some("380"));
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("120"));
    }

    #[test]
    fn unchanged_values_are_never_written() {
        // Every setting already equals what the entering mode would write.
        let mut store = Store::with(&[
            ("LanelessCentering", "150"),
            ("LanelessCenteringAuto", "0"),
            ("JetlinkLaneChangeBoost", "150"),
            ("StopGoLongAssist", "2"),
            ("StopGoStartStrength", "5"),
            ("KovaLaneCentering", "1"),
            ("KovaLowSpeedCentering", "1"),
            ("KovaCurveSlowdown", "1"),
            ("KovaApproachSlowdown", "0"),
            ("KovaLaunchProfile", "0"),
            ("StopDistanceCarrot", "500"),
        ]);
        store.sync(ControlMode::Kova);
        let swap = store.sync(ControlMode::Rust);
        assert!(swap.switched && swap.write_record);
        assert!(
            swap.writes.is_empty(),
            "defaults already matched: {:?}",
            swap.writes
        );
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched && swap.write_record);
        assert!(
            swap.writes.is_empty(),
            "restored values already matched: {:?}",
            swap.writes
        );
    }

    #[test]
    fn only_the_values_that_change_are_written_on_a_restore() {
        let mut store = Store::default();
        for key in ALL_PROFILE_KEYS {
            store.values.insert(key, "7".to_owned());
        }
        for &(key, value) in KOVA_DEFAULTS.iter().chain(RUST_DEFAULTS.iter()) {
            store.values.insert(key, value.to_owned());
        }
        store.sync(ControlMode::Kova); // marker only
        let swap = store.sync(ControlMode::Rust); // snapshot Kova, override Rust defaults
        assert!(swap.writes.is_empty(), "{:?}", swap.writes);
        // Change exactly two settings in Rust.
        store.values.insert("StopDistanceCarrot", "600".to_owned());
        store.values.insert("TFollowGap1", "110".to_owned());
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched);
        // Every other key is identical between the Rust state and the Kova
        // profile snapshot (both taken from the same store), so only the two
        // edited values need a write.
        let changed: BTreeSet<_> = swap.writes.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            changed,
            BTreeSet::from(["StopDistanceCarrot", "TFollowGap1"])
        );
        assert_eq!(store.get("StopDistanceCarrot").as_deref(), Some("7"));
        assert_eq!(store.get("TFollowGap1").as_deref(), Some("7"));
    }

    #[test]
    fn missing_keys_are_omitted_and_never_restored_as_empty_strings() {
        let mut store = Store::with(&[("StopDistanceCarrot", "500")]);
        store.sync(ControlMode::Kova);
        store.sync(ControlMode::Rust);
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        // The Kova snapshot holds only the one value that existed then.
        assert_eq!(record["kova"].as_object().unwrap().len(), 1);
        assert!(record["kova"]["StopDistanceCarrot"] == "500");
        assert!(record["kova"].get("KovaApproachSlowdown").is_none());

        // A key the Kova snapshot never had must not be clobbered with "".
        store.values.insert("KovaApproachSlowdown", "1".to_owned());
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched);
        assert!(!swap
            .writes
            .iter()
            .any(|(key, _)| *key == "KovaApproachSlowdown"));
        assert!(swap.writes.iter().all(|(_, value)| !value.is_empty()));
        assert_eq!(store.get("KovaApproachSlowdown").as_deref(), Some("1"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        for name in ["kova", "rust"] {
            for (key, value) in record[name].as_object().unwrap() {
                assert_eq!(
                    value.as_str().map(str::is_empty),
                    Some(false),
                    "{name}.{key}"
                );
            }
        }
    }

    #[test]
    fn the_profile_defaults_are_the_agreed_values() {
        assert_eq!(
            Mode::Kova.defaults(),
            &[
                ("KovaLaneCentering", "1"),
                ("KovaLowSpeedCentering", "1"),
                ("KovaCurveSlowdown", "1"),
                ("KovaApproachSlowdown", "0"),
                ("KovaLaunchProfile", "0"),
                ("StopGoLongAssist", "2"),
            ]
        );
        assert_eq!(
            Mode::Rust.defaults(),
            &[
                ("LanelessCentering", "150"),
                ("LanelessCenteringAuto", "0"),
                ("JetlinkLaneChangeBoost", "150"),
                ("StopGoLongAssist", "2"),
                ("StopGoStartStrength", "5"),
            ]
        );
    }

    #[test]
    fn the_record_round_trips_through_json() {
        let swap = swap(None, ControlMode::Rust, |_| {
            panic!("first start must not read any value")
        });
        let parsed: Value = serde_json::from_str(&swap.record).unwrap();
        assert_eq!(parsed["applied"], 1);
        assert_eq!(parsed["kova"].as_object().unwrap().len(), 0);
        assert_eq!(parsed["rust"].as_object().unwrap().len(), 0);
        // swap_map reads from a plain map like the closure form.
        let values = HashMap::from([("KovaLaneCentering", "0".to_owned())]);
        let swap = swap_map(None, ControlMode::Kova, &values);
        assert!(swap.writes.is_empty());
        let swap = swap_map(Some(&swap.record), ControlMode::Rust, &values);
        assert!(swap.switched);
        let record: Value = serde_json::from_str(&swap.record).unwrap();
        assert_eq!(record["kova"]["KovaLaneCentering"], "0");
    }

    #[test]
    fn the_profile_record_stays_small_for_every_key() {
        let mut store = Store::default();
        for key in ALL_PROFILE_KEYS {
            store.values.insert(key, "123".to_owned());
        }
        store.sync(ControlMode::Kova);
        store.sync(ControlMode::Rust);
        store.sync(ControlMode::Kova);
        let record = store.get(PROFILE_KEY).unwrap();
        let parsed: Value = serde_json::from_str(&record).unwrap();
        assert_eq!(
            parsed["kova"].as_object().unwrap().len(),
            ALL_PROFILE_KEYS.len()
        );
        assert_eq!(
            parsed["rust"].as_object().unwrap().len(),
            ALL_PROFILE_KEYS.len()
        );
        eprintln!(
            "ControlModeProfiles JSON with {} keys per mode: {} bytes (kova {} + rust {})",
            ALL_PROFILE_KEYS.len(),
            record.len(),
            parsed["kova"].to_string().len(),
            parsed["rust"].to_string().len()
        );
        // A few KB per mode, comfortably below any Param size concern.
        assert!(
            record.len() > 2_000 && record.len() < 64 * 1024,
            "{}",
            record.len()
        );
    }

    #[test]
    fn all_profile_keys_cover_carrot_settings_minus_blacklist() {
        // No duplicate or blacklisted key may be managed.
        let unique: BTreeSet<_> = ALL_PROFILE_KEYS.iter().copied().collect();
        assert_eq!(unique.len(), ALL_PROFILE_KEYS.len());
        for key in BLACKLIST {
            assert!(!ALL_PROFILE_KEYS.contains(&key), "{key} is blacklisted");
        }
        assert!(ALL_PROFILE_KEYS.len() >= 200, "{}", ALL_PROFILE_KEYS.len());

        // Every key required by the brief is on the managed list.
        for key in [
            "KovaLaneCentering",
            "KovaLowSpeedCentering",
            "KovaCurveSlowdown",
            "KovaApproachSlowdown",
            "KovaLaunchProfile",
            "LanelessCentering",
            "LanelessCenteringAuto",
            "JetlinkLaneChangeBoost",
            "StopGoLongAssist",
            "StopGoStartStrength",
            "StopDistanceCarrot",
            "TFollowGap1",
            "CustomSteerMax",
        ] {
            assert!(ALL_PROFILE_KEYS.contains(&key), "{key} must be managed");
        }
        for (key, _) in KOVA_DEFAULTS.iter().chain(RUST_DEFAULTS.iter()) {
            assert!(
                ALL_PROFILE_KEYS.contains(key),
                "{key} default is not managed"
            );
        }

        // Every carrot_settings.json param is either managed or blacklisted.
        const CARROT_SETTINGS: &str =
            include_str!("../../../../openpilot/selfdrive/carrot_settings.json");
        let settings: Value = serde_json::from_str(CARROT_SETTINGS).unwrap();
        let params = settings["params"].as_array().unwrap();
        let mut from_settings = 0usize;
        for item in params {
            let name = item["name"].as_str().unwrap();
            let managed = ALL_PROFILE_KEYS.contains(&name);
            let blocked = BLACKLIST.contains(&name);
            assert!(
                managed ^ blocked,
                "{name}: managed={managed} blocked={blocked}"
            );
            if managed {
                from_settings += 1;
            }
        }
        // The five Kova switches are not in carrot_settings.json.
        assert_eq!(ALL_PROFILE_KEYS.len(), from_settings + 5);

        // Everything managed is PERSISTENT in params_keys.h; the volatile
        // carrot settings keys are blacklisted instead.
        const PARAMS_KEYS: &str = include_str!("../../../../openpilot/common/params_keys.h");
        let persistent = |key: &str| -> Option<bool> {
            let quoted = format!("\"{key}\"");
            PARAMS_KEYS.lines().find_map(|line| {
                let index = line.find(&quoted)?;
                let rest = &line[index + quoted.len()..];
                let rest = rest.trim_start();
                if !rest.starts_with(", {") {
                    return None;
                }
                Some(rest.contains("PERSISTENT"))
            })
        };
        for key in ALL_PROFILE_KEYS {
            assert_eq!(persistent(key), Some(true), "{key} is not PERSISTENT");
        }
        for key in [
            "CanfdBlinkerTest",
            "ClassicCgwBlinkerTest",
            "CanfdBlinkerKickTest",
            "CanfdBvmView",
        ] {
            assert_eq!(persistent(key), Some(false), "{key}");
            assert!(BLACKLIST.contains(&key), "{key}");
        }
        // Self/recursion, learned and device/security keys are blacklisted.
        for key in [
            "ControlMode",
            "ControlModeProfiles",
            "CarrotWebMode",
            "HotspotOnBoot",
            "GithubSshKeys",
            "DongleId",
            "LiveTorqueParameters",
            "KovaLaneCenteringLearned",
            "SteeringLearnReset",
            "LanelessCenteringLearned",
        ] {
            assert!(BLACKLIST.contains(&key), "{key}");
            assert!(!ALL_PROFILE_KEYS.contains(&key), "{key}");
        }
    }
}
