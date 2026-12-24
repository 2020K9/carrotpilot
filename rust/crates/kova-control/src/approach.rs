//! Early approach to a slower lead, ported from the `get_approach_decel` and
//! `update_approach` blocks of
//! `openpilot/kovapilot/addon/longitudinal_planner.py`.
//!
//! Closing in on a slower lead from well beyond the following gap starts an
//! early, gentle, constant deceleration that removes the speed difference by
//! the time the normal gap is reached. It is only ever one more braking
//! candidate (min), so it can only add braking.

const STOP_DISTANCE: f64 = 6.0;
/// m/s², start once removing the speed difference needs this much.
const APPROACH_DECEL_START: f64 = 0.3;
/// m/s², stop below this (hysteresis).
const APPROACH_DECEL_STOP: f64 = 0.15;
/// m/s², a lead first needing more (late detection, cut-in) is left to the MPC.
const APPROACH_DECEL_MAX: f64 = 1.5;
/// m/s closing speed to start.
const APPROACH_MIN_CLOSING: f64 = 1.0;
/// m/s closing speed to keep going.
const APPROACH_HOLD_CLOSING: f64 = 0.5;
/// m beyond the following gap to start.
const APPROACH_MIN_EXCESS: f64 = 10.0;
/// m beyond the following gap to keep going.
const APPROACH_HOLD_EXCESS: f64 = 3.0;
/// m/s³.
const APPROACH_JERK: f64 = 1.0;

/// One lead as the approach calculation sees it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lead {
    pub present: bool,
    pub d_rel: f64,
    pub v_lead: f64,
}

/// Constant deceleration (positive m/s²) that brings `v_ego` to the lead speed
/// exactly at the following gap, or `None`.
pub fn get_approach_decel(lead: &Lead, v_ego: f64, t_follow: f64, active: bool) -> Option<f64> {
    get_approach_decel_scaled(lead, v_ego, t_follow, active, STOP_DISTANCE)
}

/// `get_approach_decel(..., stop_dist)`: kova_stopscale_1222 passes the
/// frame's stop distance (6 m on other brands).
pub fn get_approach_decel_scaled(
    lead: &Lead,
    v_ego: f64,
    t_follow: f64,
    active: bool,
    stop_dist: f64,
) -> Option<f64> {
    if !lead.present {
        return None;
    }
    let closing = v_ego - lead.v_lead;
    let excess = lead.d_rel - (t_follow * lead.v_lead + stop_dist);
    let (min_closing, min_excess) = if active {
        (APPROACH_HOLD_CLOSING, APPROACH_HOLD_EXCESS)
    } else {
        (APPROACH_MIN_CLOSING, APPROACH_MIN_EXCESS)
    };
    if closing < min_closing || excess < min_excess {
        return None;
    }
    Some(closing * closing / (2. * excess))
}

#[derive(Clone, Debug, Default)]
pub struct Approach {
    active: bool,
    a_approach: Option<f64>,
    /// kova_stopscale_1222: the frame's stop distance (6 m default).
    stop_dist: Option<f64>,
}

impl Approach {
    pub fn is_active(&self) -> bool {
        self.active
    }
    pub fn decel(&self) -> Option<f64> {
        self.a_approach
    }

    /// The frame's stop distance (6 m when never set, as other brands).
    pub fn set_stop_dist(&mut self, stop_dist: f64) {
        self.stop_dist = stop_dist.is_finite().then_some(stop_dist);
    }

    /// The braking candidate (negative m/s²) this frame, or `None`.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        leads: [Lead; 2],
        v_ego: f64,
        t_follow: f64,
        a_prev: f64,
        enabled: bool,
        a_others: f64,
        dt: f64,
    ) -> Option<f64> {
        if !enabled {
            self.active = false;
            self.a_approach = None;
            return None;
        }
        let mut a_req: Option<f64> = None;
        let stop_dist = self.stop_dist.unwrap_or(STOP_DISTANCE);
        for lead in &leads {
            if let Some(a) =
                get_approach_decel_scaled(lead, v_ego, t_follow, self.active, stop_dist)
            {
                if a_req.is_none_or(|current| a > current) {
                    a_req = Some(a);
                }
            }
        }
        if self.active {
            self.active = a_req.is_some_and(|a| a >= APPROACH_DECEL_STOP);
        } else {
            self.active = a_req
                .is_some_and(|a| (APPROACH_DECEL_START..=APPROACH_DECEL_MAX).contains(&a));
        }
        let step = APPROACH_JERK * dt;
        if self.active {
            let prev = self.a_approach.unwrap_or(a_prev);
            let target = -a_req.unwrap_or(0.).min(APPROACH_DECEL_MAX);
            self.a_approach = Some(target.clamp(prev - step, prev + step));
        } else if let Some(a) = &mut self.a_approach {
            // release at the same jerk; gone once the other candidates ask for less acceleration
            *a += step;
            if *a >= a_others {
                self.a_approach = None;
            }
        }
        self.a_approach
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slower_lead_far_ahead_gets_a_gentle_constant_deceleration() {
        let lead = Lead {
            present: true,
            d_rel: 80.,
            v_lead: 20.,
        };
        // closing 5 m/s, excess 80 - (1.5*20 + 6) = 44 m → 25/88 = 0.284 m/s²
        let a = get_approach_decel(&lead, 25., 1.5, false).unwrap();
        assert!((a - 25. / 88.).abs() < 1e-12);
        assert!(get_approach_decel(&lead, 25., 1.5, false).unwrap() > 0.);
        // Too small a request is not started (hysteresis).
        assert!(get_approach_decel(&lead, 25., 1.5, true).is_some());
        let slow = Lead {
            present: true,
            d_rel: 80.,
            v_lead: 20.,
        };
        assert!(get_approach_decel(&slow, 20.1, 1.5, false).is_none());
        // kova_stopscale_1222: a shorter frame stop distance asks for slightly more.
        let scaled = get_approach_decel_scaled(&lead, 25., 1.5, false, 4.5).unwrap();
        let expected = 25. / (2. * (80. - (1.5 * 20. + 4.5)));
        assert!((scaled - expected).abs() < 1e-12, "{scaled} vs {expected}");
    }

    #[test]
    fn the_candidate_comes_in_at_one_m_per_s3_and_releases_when_others_allow() {
        let mut a = Approach::default();
        let leads = [
            Lead {
                present: true,
                d_rel: 80.,
                v_lead: 20.,
            },
            Lead::default(),
        ];
        // closing 6 m/s, excess 44 m → 36/88 = 0.409 m/s² (in the start window 0.3..1.5)
        let first = a.update(leads, 26., 1.5, 0., true, 2.0, 0.05).unwrap();
        assert!(first < 0. && first >= -0.05 * 1.5 - 1e-9, "{first}");
        let mut last = first;
        for _ in 0..80 {
            last = a.update(leads, 26., 1.5, 0., true, 2.0, 0.05).unwrap();
        }
        assert!((last + 36. / 88.).abs() < 0.02, "{last}");
        // gone: the other candidates ask for more deceleration than it
        let none = a.update([Lead::default(), Lead::default()], 26., 1.5, last, true, -5.0, 0.05);
        assert!(none.is_none());
    }
}
