//! Driving personality tables, ported from
//! `openpilot/kovapilot/config/personality_weights.py`.
//!
//! The comma driving personality (distance button 1-4) picks the acceleration
//! limits, MPC acceleration-change weight and launch/turn reactions. Standard
//! (2) is the behaviour before these weights existed. Unknown values read as
//! standard, as in KovaPilot.

use crate::follow_boost::{FOLLOW_BOOST_DEFAULT, FOLLOW_BOOST_RELAXED, FOLLOW_BOOST_AGGRESSIVE, FOLLOW_BOOST_MORE_RELAXED};
use crate::launch::{LaunchReaction, TurnReaction};

/// `log.LongitudinalPersonality` (cereal: aggressive 0, standard 1, relaxed 2,
/// moreRelaxed 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Personality {
    Aggressive,
    #[default]
    Standard,
    Relaxed,
    MoreRelaxed,
}

impl Personality {
    /// The table key for a raw enum value or nothing; unknown means standard.
    pub fn from_raw(raw: Option<i64>) -> Self {
        match raw {
            Some(0) => Self::Aggressive,
            Some(1) => Self::Standard,
            Some(2) => Self::Relaxed,
            Some(3) => Self::MoreRelaxed,
            _ => Self::Standard,
        }
    }
}

/// Highest acceleration of the cruise candidate (m/s²), at or under 40 km/h
/// and from 80 km/h on (linear between).
pub const CRUISE_ACCEL_MAX_BP: [f64; 2] = [40.0 / 3.6, 80.0 / 3.6];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CruiseAccelLimits {
    pub a_min: f64,
    pub a_max_low: f64,
    pub a_max_high: f64,
}

// `personality_weights.CRUISE_ACCEL_LIMITS` (in a turn: TURN_CRUISE_ACCEL_LIMITS).
const fn cruise(a_min: f64, low: f64, high: f64) -> CruiseAccelLimits {
    CruiseAccelLimits {
        a_min,
        a_max_low: low,
        a_max_high: high,
    }
}

const ACCEL_MAX: f64 = 2.0;

const CRUISE_ACCEL_LIMITS: [CruiseAccelLimits; 4] = [
    cruise(-0.8, ACCEL_MAX, ACCEL_MAX),
    cruise(-0.5, ACCEL_MAX, ACCEL_MAX),
    cruise(-0.4, 1.6, 1.1),
    cruise(-0.3, 1.3, 0.9),
];

const TURN_CRUISE_ACCEL_LIMITS: [CruiseAccelLimits; 4] = [
    cruise(-0.8, ACCEL_MAX, ACCEL_MAX),
    cruise(-0.5, ACCEL_MAX, ACCEL_MAX),
    cruise(-0.4, 1.2, 0.8),
    cruise(-0.3, 0.9, 0.6),
];

// `MPC_JERK_FACTOR` / `TURN_MPC_JERK_FACTOR`.
const MPC_JERK_FACTOR: [f64; 4] = [0.3, 0.8, 0.85, 0.9];
const TURN_MPC_JERK_FACTOR: [f64; 4] = [0.5, 1.0, 1.0, 1.0];

const fn index(p: Personality) -> usize {
    match p {
        Personality::Aggressive => 0,
        Personality::Standard => 1,
        Personality::Relaxed => 2,
        Personality::MoreRelaxed => 3,
    }
}

fn limits_at(limits: CruiseAccelLimits, v_ego: f64) -> (f64, f64) {
    let mut a_max = limits.a_max_low;
    let [low, high] = CRUISE_ACCEL_MAX_BP;
    if limits.a_max_high != limits.a_max_low && v_ego.is_finite() && v_ego > low {
        a_max = if v_ego >= high {
            limits.a_max_high
        } else {
            limits.a_max_low
                + (v_ego - low) / (high - low) * (limits.a_max_high - limits.a_max_low)
        };
    }
    (limits.a_min, a_max)
}

/// `(a_min, a_max)` of the planner cruise candidate towards the set speed for
/// this personality at `v_ego` m/s.
pub fn cruise_accel_limits(personality: Personality, v_ego: f64) -> (f64, f64) {
    limits_at(CRUISE_ACCEL_LIMITS[index(personality)], v_ego)
}

/// The same in a turn and after it until the launch state is done.
pub fn turn_cruise_accel_limits(personality: Personality, v_ego: f64) -> (f64, f64) {
    limits_at(TURN_CRUISE_ACCEL_LIMITS[index(personality)], v_ego)
}

/// The lead MPC acceleration change factor for this personality.
pub fn mpc_jerk_factor(personality: Personality) -> f64 {
    MPC_JERK_FACTOR[index(personality)]
}

/// The same in a turn and after it until the launch state is done.
pub fn turn_mpc_jerk_factor(personality: Personality) -> f64 {
    TURN_MPC_JERK_FACTOR[index(personality)]
}

/// Launch from a standstill (`LAUNCH_PROFILE`; `turn` parts are `TURN_PROFILE`,
/// `stand_release_confirm_ns` 0.5 s on every level).
pub fn launch_profile(personality: Personality) -> LaunchReaction {
    let turn = |p| match p {
        Personality::Aggressive => TurnReaction {
            jerk: None,
            accel_cap: 2.0,
        },
        Personality::Standard => TurnReaction {
            jerk: Some(1.6),
            accel_cap: 1.6,
        },
        Personality::Relaxed => TurnReaction {
            jerk: Some(1.0),
            accel_cap: 1.2,
        },
        Personality::MoreRelaxed => TurnReaction {
            jerk: Some(0.6),
            accel_cap: 0.9,
        },
    };
    let (jerk, accel_cap, stand_release_jerk) = match personality {
        Personality::Aggressive => (None, 2.0, Some(2.0)),
        Personality::Standard => (Some(2.0), 2.0, None),
        Personality::Relaxed => (Some(1.3), 1.6, None),
        Personality::MoreRelaxed => (Some(0.8), 1.3, None),
    };
    LaunchReaction {
        start_hold_ns: 0,
        lead_hold_ns: None,
        creep_accel: None,
        jerk,
        accel_cap,
        turn: Some(turn(personality)),
        stand_release_confirm_ns: 500_000_000,
        stand_release_jerk,
    }
}

/// `free_accel.raise_accel`: free-road climb acceleration (m/s²) by personality.
pub fn raise_accel(personality: Personality) -> f64 {
    match personality {
        Personality::Aggressive => 1.0,
        Personality::Standard => 0.7,
        Personality::Relaxed => 0.55,
        Personality::MoreRelaxed => 0.45,
    }
}

/// `follow_boost.follow_boost_values`: (bias m/s², share of model accel).
pub fn follow_boost_values(personality: Personality) -> (f64, f64) {
    match personality {
        Personality::Aggressive => FOLLOW_BOOST_AGGRESSIVE,
        Personality::Standard => FOLLOW_BOOST_DEFAULT,
        Personality::Relaxed => FOLLOW_BOOST_RELAXED,
        Personality::MoreRelaxed => FOLLOW_BOOST_MORE_RELAXED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_personality_reads_as_standard() {
        assert_eq!(Personality::from_raw(None), Personality::Standard);
        assert_eq!(Personality::from_raw(Some(9)), Personality::Standard);
        assert_eq!(Personality::from_raw(Some(0)), Personality::Aggressive);
        assert_eq!(Personality::from_raw(Some(3)), Personality::MoreRelaxed);
        assert_eq!(cruise_accel_limits(Personality::Standard, 20.), (-0.5, 2.0));
        assert_eq!(mpc_jerk_factor(Personality::Standard), 0.8);
    }

    #[test]
    fn relaxed_levels_open_the_accel_cap_between_40_and_80_kph() {
        let (a_min, a_max) = cruise_accel_limits(Personality::Relaxed, 60.0 / 3.6);
        assert_eq!(a_min, -0.4);
        assert!((a_max - 1.35).abs() < 1e-9, "{a_max}");
        assert_eq!(cruise_accel_limits(Personality::Relaxed, 10.), (-0.4, 1.6));
        assert_eq!(cruise_accel_limits(Personality::Relaxed, 30.), (-0.4, 1.1));
        // In a turn the older limits apply.
        assert_eq!(turn_cruise_accel_limits(Personality::MoreRelaxed, 30.), (-0.3, 0.6));
    }

    #[test]
    fn launch_levels_follow_the_kova_table() {
        let standard = launch_profile(Personality::Standard);
        assert_eq!(standard.jerk, Some(2.0));
        assert_eq!(standard.accel_cap, 2.0);
        assert_eq!(standard.turn.unwrap().jerk, Some(1.6));
        let aggressive = launch_profile(Personality::Aggressive);
        assert_eq!(aggressive.jerk, None);
        assert_eq!(aggressive.stand_release_jerk, Some(2.0));
        assert_eq!(raise_accel(Personality::MoreRelaxed), 0.45);
    }
}
