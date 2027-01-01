//! Per-control-mode settings profiles (`ControlModeProfiles` Param).
//!
//! The 당근웹 도구 page and the app write the Kova switches and the Rust-only
//! settings as plain Params. Switching `ControlMode` should also swap those
//! settings so each controller keeps its own values:
//!
//! ```json
//! {"applied": 2, "kova": {"KovaLaneCentering": "0", ...}, "rust": {"LanelessCentering": "150", ...}}
//! ```
//!
//! * `applied` is the `ControlMode` (`1` Rust, `2` Kova) whose settings are
//!   currently in Params.
//! * First start (no marker, or an unreadable record): the record is created
//!   with `applied` = the current `ControlMode` and **no setting is touched**,
//!   so values the driver already has are never overwritten.
//! * When `ControlMode` differs from `applied`: the leaving mode's managed keys
//!   are snapshotted from Params into its map (everything the driver changed
//!   by hand is remembered there), then the entering mode's managed keys are
//!   written from its saved map, or the defaults below when it has none, and
//!   `applied` is set to the new mode.
//! * A mode only writes its own managed keys, never the other mode's
//!   (`StopGoLongAssist` is the one shared key; its default is `2` in both).
//!
//! This module is pure: the caller reads the current values, applies `writes`
//! through its Params and stores `record` when `write_record` is set.

use crate::ControlMode;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Param key holding the profile record (PERSISTENT, JSON).
pub const PROFILE_KEY: &str = "ControlModeProfiles";

/// Keys the Kova mode (`ControlMode` 2) manages.
pub const KOVA_KEYS: [&str; 6] = [
    "KovaLaneCentering",
    "KovaLowSpeedCentering",
    "KovaCurveSlowdown",
    "KovaApproachSlowdown",
    "KovaLaunchProfile",
    "StopGoLongAssist",
];

/// Keys the Rust mode (`ControlMode` 1) manages.
pub const RUST_KEYS: [&str; 5] = [
    "LanelessCentering",
    "LanelessCenteringAuto",
    "JetlinkLaneChangeBoost",
    "StopGoLongAssist",
    "StopGoStartStrength",
];

/// Kova profile used when no Kova profile has been saved yet.
pub const KOVA_DEFAULTS: [(&str, &str); 6] = [
    ("KovaLaneCentering", "1"),
    ("KovaLowSpeedCentering", "1"),
    ("KovaCurveSlowdown", "1"),
    ("KovaApproachSlowdown", "0"),
    ("KovaLaunchProfile", "0"),
    ("StopGoLongAssist", "2"),
];

/// Rust profile used when no Rust profile has been saved yet.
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
        match self {
            Self::Rust => &RUST_KEYS,
            Self::Kova => &KOVA_KEYS,
        }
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
    /// Setting values to write, in order (empty on first start or no change).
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
    // 1. Snapshot what the leaving mode has right now (the driver's edits).
    for key in old.keys() {
        match current(key) {
            Some(value) => {
                record.map_mut(old).insert((*key).to_owned(), Value::String(value));
            }
            None => {
                record.map_mut(old).remove(*key);
            }
        }
    }
    // 2. Write the entering mode's saved profile, or its defaults.
    let mut writes = Vec::new();
    for (key, default) in mode.defaults() {
        let value = record
            .map(mode)
            .get(*key)
            .and_then(Value::as_str)
            .map_or_else(|| (*default).to_owned(), str::to_owned);
        writes.push((*key, value));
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
        assert!(!second.write_record, "no rewrite while the mode is unchanged");
        assert!(second.writes.is_empty());
    }

    #[test]
    fn a_corrupt_or_incomplete_record_is_a_first_start() {
        for text in ["", "not json", "{}", "{\"applied\":3}", "{\"applied\":\"x\"}", "[]"] {
            let mut values = Store::with(&[("KovaLaneCentering", "0")]).values;
            values.insert(PROFILE_KEY, text.to_owned());
            let mut store = Store { values };
            let swap = store.sync(ControlMode::Kova);
            assert!(!swap.switched, "{text}");
            assert!(swap.write_record, "{text}");
            assert!(swap.writes.is_empty(), "{text}");
            assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("0"), "{text}");
            let record: Value = serde_json::from_str(&swap.record).unwrap();
            assert_eq!(record["applied"], 2, "{text}");
        }
    }

    #[test]
    fn kova_to_rust_snapshots_kova_and_restores_rust_defaults() {
        let mut store = Store::with(&[
            ("KovaLaneCentering", "0"),
            ("KovaCurveSlowdown", "1"),
            ("StopGoLongAssist", "1"),
        ]);
        // First start in Kova mode: record only.
        store.sync(ControlMode::Kova);
        // Switch to Rust: Kova values are snapshotted, Rust defaults written.
        let swap = store.sync(ControlMode::Rust);
        assert!(swap.switched);
        let writes: HashMap<_, _> = swap.writes.iter().cloned().collect();
        assert_eq!(
            writes.keys().copied().collect::<std::collections::BTreeSet<_>>(),
            RUST_KEYS.into_iter().collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("150"));
        assert_eq!(store.get("LanelessCenteringAuto").as_deref(), Some("0"));
        assert_eq!(store.get("JetlinkLaneChangeBoost").as_deref(), Some("150"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("2"));
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("5"));
        // Kova-only keys were not written by the Rust profile.
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("0"));
        assert_eq!(store.get("KovaCurveSlowdown").as_deref(), Some("1"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 1);
        assert_eq!(record["kova"]["KovaLaneCentering"], "0");
        assert_eq!(record["kova"]["StopGoLongAssist"], "1");
    }

    #[test]
    fn saved_rust_values_are_restored_after_a_round_trip_with_edits() {
        // Start in Rust with the driver's own values.
        let mut store = Store::with(&[
            ("LanelessCentering", "120"),
            ("LanelessCenteringAuto", "1"),
            ("JetlinkLaneChangeBoost", "90"),
            ("StopGoLongAssist", "0"),
            ("StopGoStartStrength", "3"),
            ("KovaLaneCentering", "0"), // stale Kova value from an older build
        ]);
        store.sync(ControlMode::Rust);

        // Rust -> Kova: Rust snapshot kept, Kova defaults applied.
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched);
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("1"));
        assert_eq!(store.get("KovaLowSpeedCentering").as_deref(), Some("1"));
        assert_eq!(store.get("KovaCurveSlowdown").as_deref(), Some("1"));
        assert_eq!(store.get("KovaApproachSlowdown").as_deref(), Some("0"));
        assert_eq!(store.get("KovaLaunchProfile").as_deref(), Some("0"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("2"));
        // Rust-only keys untouched while in Kova.
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("120"));
        assert_eq!(store.get("LanelessCenteringAuto").as_deref(), Some("1"));
        assert_eq!(store.get("JetlinkLaneChangeBoost").as_deref(), Some("90"));
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("3"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 2);
        assert_eq!(record["rust"]["LanelessCentering"], "120");
        assert_eq!(record["rust"]["StopGoStartStrength"], "3");
        assert_eq!(record["rust"]["StopGoLongAssist"], "0");

        // The driver switches two Kova settings by hand in the web page.
        store.values.insert("KovaLaneCentering", "0".into());
        store.values.insert("KovaLaunchProfile", "1".into());
        // Plain use in the same mode writes nothing.
        assert!(!store.sync(ControlMode::Kova).write_record);

        // Kova -> Rust: the edited Kova values are snapshotted, the Rust
        // values the driver had come back exactly.
        let swap = store.sync(ControlMode::Rust);
        assert!(swap.switched);
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("120"));
        assert_eq!(store.get("LanelessCenteringAuto").as_deref(), Some("1"));
        assert_eq!(store.get("JetlinkLaneChangeBoost").as_deref(), Some("90"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("0"));
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("3"));
        // Kova-only keys left as they were.
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("0"));
        assert_eq!(store.get("KovaLaunchProfile").as_deref(), Some("1"));
        let record: Value = serde_json::from_str(&store.values[PROFILE_KEY]).unwrap();
        assert_eq!(record["applied"], 1);
        assert_eq!(record["kova"]["KovaLaneCentering"], "0");
        assert_eq!(record["kova"]["KovaLaunchProfile"], "1");

        // Rust -> Kova again: the edited Kova values come back, not the
        // defaults.
        let swap = store.sync(ControlMode::Kova);
        assert!(swap.switched);
        assert_eq!(store.get("KovaLaneCentering").as_deref(), Some("0"));
        assert_eq!(store.get("KovaLowSpeedCentering").as_deref(), Some("1"));
        assert_eq!(store.get("KovaCurveSlowdown").as_deref(), Some("1"));
        assert_eq!(store.get("KovaApproachSlowdown").as_deref(), Some("0"));
        assert_eq!(store.get("KovaLaunchProfile").as_deref(), Some("1"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("2"));

        // And back once more: Rust still has the driver's own values.
        store.sync(ControlMode::Rust);
        assert_eq!(store.get("LanelessCentering").as_deref(), Some("120"));
        assert_eq!(store.get("StopGoLongAssist").as_deref(), Some("0"));
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("3"));
    }

    #[test]
    fn a_missing_key_in_the_leaving_mode_restores_the_default_not_a_stale_value() {
        // Rust had StopGoStartStrength="3" saved; on the next Rust session the
        // key is gone (cleared), so leaving Rust again must not bring "3" back.
        let mut store = Store::with(&[("StopGoStartStrength", "3")]);
        store.sync(ControlMode::Rust);
        store.sync(ControlMode::Kova);
        store.values.remove("StopGoStartStrength");
        store.sync(ControlMode::Rust);
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("3"));
        // Remove it while in Rust and go around again: the snapshot drops it.
        store.values.remove("StopGoStartStrength");
        store.sync(ControlMode::Kova);
        store.sync(ControlMode::Rust);
        assert_eq!(store.get("StopGoStartStrength").as_deref(), Some("5"));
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
        let swap = swap(
            None,
            ControlMode::Rust,
            |_| panic!("first start must not read any value"),
        );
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
}
