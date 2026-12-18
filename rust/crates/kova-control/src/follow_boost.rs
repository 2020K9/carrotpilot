//! Following-lead acceleration boost, ported from
//! `openpilot/kovapilot/longitudinal/follow_boost.py` (kova_drive10_1216).
//!
//! While a radar-matched lead drives away from us beyond the gap level's
//! following distance, the model candidate alone gets a small bias and share
//! of its own acceleration by driving personality. The lead MPC and cruise
//! candidates stay in the minimum, so the gap and set speed are never crossed
//! and braking is never changed.

use crate::personality::Personality;

const STOP_DISTANCE: f64 = 6.0;
const COMFORT_BRAKE: f64 = 2.5;

/// `follow_boost.FOLLOW_BOOST`: (bias m/s², share of the model's acceleration).
pub const FOLLOW_BOOST_AGGRESSIVE: (f64, f64) = (0.20, 0.15);
pub const FOLLOW_BOOST_DEFAULT: (f64, f64) = (0.15, 0.10);
pub const FOLLOW_BOOST_RELAXED: (f64, f64) = (0.12, 0.10);
pub const FOLLOW_BOOST_MORE_RELAXED: (f64, f64) = (0.10, 0.10);

const MIN_SPEED: f64 = 2.0;
const LEAD_PROB: f64 = 0.5;
const START_REL_SPEED: f64 = 0.5;
const HOLD_REL_SPEED: f64 = 0.2;
const START_LEAD_ACCEL: f64 = 0.2;
const HOLD_LEAD_ACCEL: f64 = 0.0;
const FOLLOW_BOOST_JERK: f64 = 0.5;

/// `long_mpc.get_T_FOLLOW` for the Kova tables (upstream_v10 gap setting off).
pub fn t_follow(personality: Personality) -> f64 {
    match personality {
        Personality::Aggressive => 1.25,
        Personality::Standard => 1.45,
        Personality::Relaxed => 1.75,
        Personality::MoreRelaxed => 2.0,
    }
}

/// `get_safe_obstacle_distance(v_ego, t_follow)`.
pub fn safe_obstacle_distance(v_ego: f64, follow: f64) -> f64 {
    v_ego * v_ego / (2. * COMFORT_BRAKE) + follow * v_ego + STOP_DISTANCE
}

/// `get_stopped_equivalence_factor(v_lead)`.
pub fn stopped_equivalence(v_lead: f64) -> f64 {
    v_lead * v_lead / (2. * COMFORT_BRAKE)
}

/// The lead MPC's distance at these speeds for the gap level.
pub fn following_distance(v_ego: f64, v_lead: f64, personality: Personality) -> f64 {
    safe_obstacle_distance(v_ego, t_follow(personality)) - stopped_equivalence(v_lead)
}

/// One radar lead seen by the planner.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lead {
    pub present: bool,
    pub radar: bool,
    pub d_rel: f64,
    pub v_lead: f64,
    pub a_lead_k: f64,
    pub model_prob: f64,
}

#[derive(Clone, Debug, Default)]
pub struct FollowBoost {
    dt: f64,
    active: bool,
    boost: f64,
}

impl FollowBoost {
    pub fn new(dt: f64) -> Self {
        Self {
            dt,
            active: false,
            boost: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.boost = 0.0;
    }

    pub fn boost(&self) -> f64 {
        self.boost
    }

    fn gate(&self, lead: Option<&Lead>, v_ego: f64, personality: Personality) -> bool {
        let Some(lead) = lead else { return false };
        if !lead.present || !lead.radar {
            return false;
        }
        let values = [lead.d_rel, lead.v_lead, lead.a_lead_k, lead.model_prob];
        if values.iter().any(|v| !v.is_finite())
            || lead.d_rel <= 0.0
            || lead.model_prob < LEAD_PROB
        {
            return false;
        }
        let (rel, acc) = if self.active {
            (HOLD_REL_SPEED, HOLD_LEAD_ACCEL)
        } else {
            (START_REL_SPEED, START_LEAD_ACCEL)
        };
        if lead.v_lead - v_ego < rel || lead.a_lead_k < acc {
            return false;
        }
        lead.d_rel >= following_distance(v_ego, lead.v_lead, personality)
    }

    /// The model candidate: `a_e2e`, or `a_e2e + boost` while following a lead
    /// that pulls away.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        enabled: bool,
        lead: Option<&Lead>,
        v_ego: f64,
        a_e2e: f64,
        should_stop_e2e: bool,
        held: bool,
        personality: Personality,
        boost_values: (f64, f64),
    ) -> f64 {
        let ok = enabled
            && !held
            && !should_stop_e2e
            && v_ego.is_finite()
            && v_ego >= MIN_SPEED
            && a_e2e.is_finite()
            && a_e2e >= 0.0
            && self.gate(lead, v_ego, personality);
        if !ok {
            self.reset();
            return a_e2e;
        }
        self.active = true;
        let (bias, share) = boost_values;
        let target = bias + share * a_e2e;
        self.boost = target.min(self.boost + FOLLOW_BOOST_JERK * self.dt);
        a_e2e + self.boost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lead(v_lead: f64, d_rel: f64) -> Lead {
        Lead {
            present: true,
            radar: true,
            d_rel,
            v_lead,
            a_lead_k: 0.5,
            model_prob: 0.9,
        }
    }

    #[test]
    fn no_boost_without_a_pulling_away_radar_lead() {
        let mut f = FollowBoost::new(0.05);
        let l = lead(20.1, 60.);
        assert_eq!(
            f.update(true, Some(&l), 20., 0.4, false, false, Personality::Standard, FOLLOW_BOOST_DEFAULT),
            0.4
        );
        assert_eq!(
            f.update(true, None, 20., 0.4, false, false, Personality::Standard, FOLLOW_BOOST_DEFAULT),
            0.4
        );
    }

    #[test]
    fn a_lead_pulling_away_beyond_the_gap_raises_the_model_candidate_at_its_jerk() {
        let mut f = FollowBoost::new(0.05);
        let l = lead(22.0, 60.);
        let standard = FOLLOW_BOOST_DEFAULT;
        let mut a = 0.4;
        // boost comes in at 0.5 m/s³ → 0.025 each step up to bias 0.15 + 0.10 * 0.4 = 0.19
        for i in 1..=10 {
            a = f.update(true, Some(&l), 20., 0.4, false, false, Personality::Standard, standard);
            let expected = (0.4 + 0.025 * f64::from(i)).min(0.4 + 0.19);
            assert!((a - expected).abs() < 1e-9, "step {i}: {a} vs {expected}");
        }
        assert!((a - 0.59).abs() < 1e-9, "{a}");
    }

    #[test]
    fn a_lead_inside_the_following_gap_or_braking_gives_nothing() {
        let mut f = FollowBoost::new(0.05);
        let close = lead(22.0, 10.);
        let braking = Lead {
            a_lead_k: -0.5,
            ..lead(22.0, 60.)
        };
        for l in [close, braking] {
            assert_eq!(
                f.update(true, Some(&l), 20., 0.4, false, false, Personality::Standard, FOLLOW_BOOST_DEFAULT),
                0.4
            );
        }
    }
}
