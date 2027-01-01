//! KovaPilot (`janpoo6427/kovapilot`, `2020K9/kovapilot` `master-jh`) control
//! laws ported to Rust so `carrotpilot` can run an alternative controller.
//!
//! The switch is the `ControlMode` Param (set from the 당근웹 도구 page):
//! `1` = the normal Rust controller (`ControlMode::Rust`, the default) and
//! `2` = the Kova controller (`ControlMode::Kova`). Both controlsd and
//! plannerd re-read it at run time (controlsd every 20 frames, plannerd every
//! 4 frames) and replace their controller at once, without waiting for a stop
//! or the next start. Only the exact text `1` / `2` counts (after trimming):
//! `2.0`, `2junk` or any other value is the Rust default, as the web page
//! shows it (`ControlMode::from_text`).
//!
//! The five 당근웹 tools switches (`KovaLaneCentering`, `KovaLowSpeedCentering`,
//! `KovaCurveSlowdown`, `KovaApproachSlowdown`, `KovaLaunchProfile`) turn the
//! matching Kova piece off independently; they matter only in Kova mode and
//! leave the Rust controller untouched. On a `ControlMode` change the
//! `profile` module swaps the settings of the two modes (`ControlModeProfiles`:
//! each mode keeps its own values, with the defaults in `profile.rs`).
//!
//! The modules are a faithful line-by-line port of the KovaPilot sources named
//! in each module header; they only compute numbers and never touch car
//! interfaces. The steering torque/PID, curvature limits, 당근 내비, 3D HUD,
//! Jetson model and K9 vehicle data stay the carrot ones in both modes.

pub mod approach;
pub mod centering;
pub mod curve;
pub mod curve_steer_decel;
pub mod follow_boost;
pub mod free_accel;
pub mod launch;
pub mod lead_restart;
pub mod personality;
pub mod profile;
pub mod stand_creep;
pub mod stop_go;

/// Param key that selects the controller (PERSISTENT, INT, default "1").
pub const PARAM_KEY: &str = "ControlMode";

/// Value stored for the Rust (default) controller.
pub const CONTROL_MODE_RUST: i64 = 1;
/// Value stored for the Kova controller.
pub const CONTROL_MODE_KOVA: i64 = 2;

/// The controller selected in the web Tools page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlMode {
    /// Existing Rust controller (default).
    #[default]
    Rust,
    /// KovaPilot control laws (`openpilot-kova-control`).
    Kova,
}

impl ControlMode {
    /// Reads the stored `ControlMode` value. Anything other than 2 (the
    /// default 1, a missing key, a corrupt value) is the Rust controller.
    pub fn from_param(value: i64) -> Self {
        if value == CONTROL_MODE_KOVA {
            Self::Kova
        } else {
            Self::Rust
        }
    }
    pub const fn as_param(self) -> i64 {
        match self {
            Self::Rust => CONTROL_MODE_RUST,
            Self::Kova => CONTROL_MODE_KOVA,
        }
    }
    pub const fn is_kova(self) -> bool {
        matches!(self, Self::Kova)
    }

    /// The stored Param text, read strictly: exactly `2` is Kova and
    /// everything else (`1`, `2.0`, `2junk`, empty, a corrupt value) is the
    /// Rust default, so a value the web page shows as Rust never runs Kova.
    pub fn from_text(value: &str) -> Self {
        if value.trim() == "2" {
            Self::Kova
        } else {
            Self::Rust
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ControlMode, CONTROL_MODE_KOVA, CONTROL_MODE_RUST};

    #[test]
    fn mode_one_is_rust_and_two_is_kova() {
        assert_eq!(ControlMode::default(), ControlMode::Rust);
        assert_eq!(ControlMode::from_param(1), ControlMode::Rust);
        assert_eq!(ControlMode::from_param(2), ControlMode::Kova);
        // A missing key reads 0 and a broken value reads anything: default Rust.
        assert_eq!(ControlMode::from_param(0), ControlMode::Rust);
        assert_eq!(ControlMode::from_param(-7), ControlMode::Rust);
        assert_eq!(ControlMode::Rust.as_param(), CONTROL_MODE_RUST);
        assert_eq!(ControlMode::Kova.as_param(), CONTROL_MODE_KOVA);
        assert!(!ControlMode::Rust.is_kova());
        assert!(ControlMode::Kova.is_kova());
    }

    #[test]
    fn only_the_exact_text_two_selects_kova() {
        assert_eq!(ControlMode::from_text("2"), ControlMode::Kova);
        assert_eq!(ControlMode::from_text(" 2\n"), ControlMode::Kova);
        assert_eq!(ControlMode::from_text("1"), ControlMode::Rust);
        // The web page shows these as Rust (its values are exactly 1 / 2),
        // so the daemons must not read them as Kova.
        for value in ["2.0", "2junk", "02", "", "bogus", "-2"] {
            assert_eq!(ControlMode::from_text(value), ControlMode::Rust, "{value}");
        }
    }
}
