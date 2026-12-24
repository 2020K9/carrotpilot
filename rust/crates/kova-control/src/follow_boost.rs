//! Following-lead acceleration boost, ported from
//! `openpilot/kovapilot/longitudinal/follow_boost.py` (kova_drive10_1216,
//! kova_boostgo_1224, kova_boostgo2_1224).
//!
//! While a radar-matched lead drives away from us beyond the gap level's
//! following distance, the model candidate alone gets a small bias and share
//! of its own acceleration by driving personality. The lead MPC and cruise
//! candidates stay in the minimum, so the gap and set speed are never crossed
//! and braking is never changed.
//!
//! kova_boostgo_1224 (12/24): once on, the hold doors get a margin (the model
//! candidate ≥ -0.05 m/s², the lead's acceleration ≥ -0.1); the start door is
//! as before. It goes out three ways: (1) the lead no longer pulls away — at
//! 0.5 m/s³; (2) a slight slowing (the lead -0.3..-0.1, the model -0.3..-0.05
//! or the gap inside the following distance) — at 1.0 m/s³; (3) in that frame
//! (a stronger brake, a hold, stop, slow, invalid, no lead). Out to 0 by (1)
//! or (2), it does not start again for 1.0 s.
//! kova_boostgo2_1224 (12/24): on or going out, the radar mark alone missing
//! while the lead is still seen goes out as (2) at 1.0 m/s³, never in one
//! frame; the start door still needs the radar mark.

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
/// The hold door's margin (was 0.0): the lead braking harder than this goes
/// out as a slight slowing; past `LEAD_BRAKE_ACCEL` in that frame.
const HOLD_LEAD_ACCEL: f64 = -0.1;
const LEAD_BRAKE_ACCEL: f64 = -0.3;
const START_MODEL_ACCEL: f64 = 0.0;
const HOLD_MODEL_ACCEL: f64 = -0.05;
const MODEL_BRAKE_ACCEL: f64 = -0.3;
const FOLLOW_BOOST_JERK: f64 = 0.5;
/// It goes out at this on a slight slowing (kova_boostgo_1224).
const FOLLOW_BOOST_OUT_JERK: f64 = 1.0;
/// After going out to 0 (the lead no longer pulling away or a slight slowing),
/// it does not start again for this long.
const RESTART_WAIT_S: f64 = 1.0;

/// The doors of a frame: 0 out in that frame, 1 a slight slowing
/// (`FOLLOW_BOOST_OUT_JERK`), 2 the lead no longer pulls away
/// (`FOLLOW_BOOST_JERK`), 3 open (on / keeps).
const DOOR_OUT: u8 = 0;
const DOOR_SOFT: u8 = 1;
const DOOR_SLOW: u8 = 2;
const DOOR_OPEN: u8 = 3;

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
    following_distance_scaled(v_ego, v_lead, personality, 1.0, STOP_DISTANCE)
}

/// `following_distance(..., t_follow_scale, stop_dist)`: the planner's gap
/// scale (1.0 on other brands) and the frame's stop distance (6 m otherwise),
/// as kova_gap70_1222 / kova_stopscale_1222 pass them.
pub fn following_distance_scaled(
    v_ego: f64,
    v_lead: f64,
    personality: Personality,
    t_follow_scale: f64,
    stop_dist: f64,
) -> f64 {
    let follow = t_follow(personality) * t_follow_scale;
    let mut distance = safe_obstacle_distance(v_ego, follow) - stopped_equivalence(v_lead);
    if stop_dist != STOP_DISTANCE {
        distance -= STOP_DISTANCE - stop_dist;
    }
    distance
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
    /// Frames left before it may start again after going out to 0.
    wait: u64,
}

impl FollowBoost {
    pub fn new(dt: f64) -> Self {
        Self {
            dt,
            active: false,
            boost: 0.0,
            wait: 0,
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.boost = 0.0;
    }

    pub fn boost(&self) -> f64 {
        self.boost
    }

    pub fn wait_frames(&self) -> u64 {
        self.wait
    }

    fn door(
        &self,
        lead: Option<&Lead>,
        v_ego: f64,
        a_e2e: f64,
        personality: Personality,
        hold: bool,
        t_follow_scale: f64,
        stop_dist: f64,
    ) -> u8 {
        let radar = lead.is_some_and(|lead| lead.radar);
        let Some(lead) = lead else {
            return DOOR_OUT;
        };
        if !lead.present || !(radar || hold) {
            return DOOR_OUT;
        }
        let values = [lead.d_rel, lead.v_lead, lead.a_lead_k, lead.model_prob];
        if values.iter().any(|v| !v.is_finite())
            || lead.d_rel <= 0.0
            || lead.model_prob < LEAD_PROB
        {
            return DOOR_OUT;
        }
        let close = lead.d_rel
            < following_distance_scaled(
                v_ego,
                lead.v_lead,
                personality,
                t_follow_scale,
                stop_dist,
            );
        if !hold {
            // The start door is as before: it needs the radar mark.
            let start = a_e2e >= START_MODEL_ACCEL
                && lead.a_lead_k >= START_LEAD_ACCEL
                && lead.v_lead - v_ego >= START_REL_SPEED
                && !close;
            return if start { DOOR_OPEN } else { DOOR_OUT };
        }
        if lead.a_lead_k < LEAD_BRAKE_ACCEL || a_e2e < MODEL_BRAKE_ACCEL {
            return DOOR_OUT;
        }
        // kova_boostgo2_1224: the radar mark alone missing (the lead still
        // present) is a slight slowing, not out in that frame.
        if !radar || lead.a_lead_k < HOLD_LEAD_ACCEL || a_e2e < HOLD_MODEL_ACCEL || close {
            return DOOR_SOFT;
        }
        if lead.v_lead - v_ego < HOLD_REL_SPEED {
            DOOR_SLOW
        } else {
            DOOR_OPEN
        }
    }

    /// The model candidate: `a_e2e`, or `a_e2e + boost` while following a lead
    /// that pulls away (no gap scale, 6 m stop distance).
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
        self.update_scaled(
            enabled,
            lead,
            v_ego,
            a_e2e,
            should_stop_e2e,
            held,
            personality,
            boost_values,
            1.0,
            STOP_DISTANCE,
        )
    }

    /// `update` with the frame's gap scale and stop distance (kova_gap70_1222
    /// / kova_stopscale_1222; 1.0 and 6 m on other brands).
    #[allow(clippy::too_many_arguments)]
    pub fn update_scaled(
        &mut self,
        enabled: bool,
        lead: Option<&Lead>,
        v_ego: f64,
        a_e2e: f64,
        should_stop_e2e: bool,
        held: bool,
        personality: Personality,
        boost_values: (f64, f64),
        t_follow_scale: f64,
        stop_dist: f64,
    ) -> f64 {
        if !(enabled
            && !held
            && !should_stop_e2e
            && v_ego.is_finite()
            && v_ego >= MIN_SPEED
            && a_e2e.is_finite())
        {
            self.reset();
            return a_e2e;
        }
        if !self.active && self.boost <= 0.0 && self.wait > 0 {
            self.wait -= 1;
            return a_e2e;
        }
        let (bias, share) = boost_values;
        let target = bias + share * a_e2e;
        let door = if self.active {
            self.door(
                lead,
                v_ego,
                a_e2e,
                personality,
                true,
                t_follow_scale,
                stop_dist,
            )
        } else if self.door(
            lead,
            v_ego,
            a_e2e,
            personality,
            false,
            t_follow_scale,
            stop_dist,
        ) == DOOR_OPEN
        {
            // Off, or going out with the start door open again: up from where it is.
            DOOR_OPEN
        } else if self.boost > 0.0 {
            let door = self.door(
                lead,
                v_ego,
                a_e2e,
                personality,
                true,
                t_follow_scale,
                stop_dist,
            );
            if door == DOOR_OPEN {
                DOOR_SLOW
            } else {
                door
            }
        } else {
            DOOR_OUT
        };
        match door {
            DOOR_OPEN => {
                self.active = true;
                self.boost = target.min(self.boost + FOLLOW_BOOST_JERK * self.dt);
                a_e2e + self.boost
            }
            DOOR_OUT => {
                self.reset();
                a_e2e
            }
            _ => {
                self.active = false;
                let jerk = if door == DOOR_SOFT {
                    FOLLOW_BOOST_OUT_JERK
                } else {
                    FOLLOW_BOOST_JERK
                };
                self.boost = (self.boost - jerk * self.dt).min(target).max(0.0);
                if self.boost <= 1e-9 {
                    self.boost = 0.0;
                    self.wait = (RESTART_WAIT_S / self.dt).round() as u64;
                }
                a_e2e + self.boost
            }
        }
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

    fn ramp_up(f: &mut FollowBoost, l: &Lead, a_e2e: f64) {
        for _ in 0..20 {
            f.update(
                true,
                Some(l),
                20.,
                a_e2e,
                false,
                false,
                Personality::Standard,
                FOLLOW_BOOST_DEFAULT,
            );
        }
        assert!(f.boost() > 0.1, "{}", f.boost());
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

    #[test]
    fn the_hold_doors_have_a_margin_and_the_boost_keeps_on_slight_braking() {
        // On: aLeadK 0.0 and a_e2e 0.0 used to drop it; now they keep it.
        let mut f = FollowBoost::new(0.05);
        let l = lead(22.0, 60.);
        ramp_up(&mut f, &l, 0.4);
        let held = Lead {
            a_lead_k: 0.0,
            ..l
        };
        let out = f.update(
            true,
            Some(&held),
            20.,
            0.0,
            false,
            false,
            Personality::Standard,
            FOLLOW_BOOST_DEFAULT,
        );
        // Still on: the boost is the target for a_e2e 0.0 (bias 0.15), not dropped.
        assert!((out - 0.15).abs() < 1e-9, "{out}");
        assert!((f.boost() - 0.15).abs() < 1e-9, "{}", f.boost());
        assert_eq!(f.wait_frames(), 0);
    }

    #[test]
    fn a_slight_slowing_goes_out_at_one_m_per_s3_and_does_not_restart_for_a_second() {
        let mut f = FollowBoost::new(0.05);
        let l = lead(22.0, 60.);
        ramp_up(&mut f, &l, 0.4);
        let before = f.boost();
        // Lead braking -0.2 (between -0.3 and -0.1): soft out at 1.0 m/s³ = 0.05 a step.
        let soft = Lead {
            a_lead_k: -0.2,
            ..l
        };
        let out = f.update(
            true,
            Some(&soft),
            20.,
            0.4,
            false,
            false,
            Personality::Standard,
            FOLLOW_BOOST_DEFAULT,
        );
        assert!((out - (0.4 + before - 0.05)).abs() < 1e-9, "{out}");
        let mut steps = 1;
        while f.boost() > 0.0 {
            f.update(
                true,
                Some(&soft),
                20.,
                0.4,
                false,
                false,
                Personality::Standard,
                FOLLOW_BOOST_DEFAULT,
            );
            steps += 1;
            assert!(steps < 20);
        }
        assert_eq!(f.wait_frames(), 20, "1.0 s at 50 ms");
        // A good lead right away: wait frames return a_e2e, no boost.
        for _ in 0..20 {
            let out = f.update(
                true,
                Some(&l),
                20.,
                0.4,
                false,
                false,
                Personality::Standard,
                FOLLOW_BOOST_DEFAULT,
            );
            assert_eq!(out, 0.4);
        }
        // After the wait it starts again, rising at 0.5 m/s³ from 0.
        let out = f.update(
            true,
            Some(&l),
            20.,
            0.4,
            false,
            false,
            Personality::Standard,
            FOLLOW_BOOST_DEFAULT,
        );
        assert!((out - 0.425).abs() < 1e-9, "{out}");
    }

    #[test]
    fn the_radar_mark_alone_missing_goes_out_soft_instead_of_in_one_frame() {
        let mut f = FollowBoost::new(0.05);
        let l = lead(22.0, 60.);
        ramp_up(&mut f, &l, 0.4);
        let before = f.boost();
        let no_radar = Lead {
            radar: false,
            ..l
        };
        let out = f.update(
            true,
            Some(&no_radar),
            20.,
            0.4,
            false,
            false,
            Personality::Standard,
            FOLLOW_BOOST_DEFAULT,
        );
        assert!(out > 0.4, "not out in that frame: {out}");
        assert!(out < 0.4 + before, "{out} vs {}", 0.4 + before);
        // It never starts on such a frame.
        let mut fresh = FollowBoost::new(0.05);
        assert_eq!(
            fresh.update(
                true,
                Some(&no_radar),
                20.,
                0.4,
                false,
                false,
                Personality::Standard,
                FOLLOW_BOOST_DEFAULT,
            ),
            0.4
        );
        assert_eq!(fresh.boost(), 0.0);
    }

    #[test]
    fn a_hard_brake_drops_the_boost_in_that_frame_without_the_restart_wait() {
        let l = lead(22.0, 60.);
        for (lead_acc, model_acc) in [(-0.31, 0.4), (0.3, -0.31)] {
            let mut g = FollowBoost::new(0.05);
            ramp_up(&mut g, &l, 0.4);
            let hard = Lead {
                a_lead_k: lead_acc,
                ..l
            };
            let out = g.update(
                true,
                Some(&hard),
                20.,
                model_acc,
                false,
                false,
                Personality::Standard,
                FOLLOW_BOOST_DEFAULT,
            );
            assert_eq!(out, model_acc);
            assert_eq!(g.boost(), 0.0);
            assert_eq!(g.wait_frames(), 0, "a hard brake may start at once");
        }
    }

    #[test]
    fn the_gap_scale_and_stop_distance_shorten_the_following_distance() {
        let base = following_distance(20., 22., Personality::Standard);
        let scaled = following_distance_scaled(20., 22., Personality::Standard, 0.75, 4.5);
        assert!(scaled < base, "{scaled} vs {base}");
        let expected = safe_obstacle_distance(20., t_follow(Personality::Standard) * 0.75)
            - stopped_equivalence(22.)
            - (6.0 - 4.5);
        assert!((scaled - expected).abs() < 1e-9);
    }
}
