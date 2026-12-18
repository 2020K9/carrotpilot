//! Free-road raise, ported from `openpilot/kovapilot/longitudinal/free_accel.py`.
//!
//! With no lead and the driving model only holding its speed, the model
//! candidate alone is lifted towards the set speed after 3 s at the driving
//! personality's raise acceleration, never past what is left to the set speed.
//! Any hold reason keeps the model value at once. The cruise candidate stays
//! in the planner minimum, so the car never goes over the set speed.

const RAISE_JERK: f64 = 0.6;
const SETTLE_TIME_S: f64 = 2.0;
const MODEL_DECEL_MIN: f64 = -0.3;
const PLAN_TIME_S: f64 = 6.0;
const PLAN_DROP_MPS: f64 = 3.0 / 3.6;
const WAIT_S: f64 = 3.0;
const TURN_TIME_S: f64 = 12.0;
const MIN_MOVING_SPEED_MPS: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RaiseState {
    #[default]
    Off,
    Waiting,
    Raising,
}

/// How much the model speed plan falls under its current speed within
/// `PLAN_TIME_S`, m/s; `None` without a usable plan.
pub fn model_plan_drop(times: &[f64], speeds: &[f64]) -> Option<f64> {
    if speeds.is_empty() || times.len() < speeds.len() || speeds.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let ahead = times
        .iter()
        .zip(speeds)
        .filter(|(t, _)| **t <= PLAN_TIME_S)
        .map(|(_, v)| *v);
    let mut minimum = f64::INFINITY;
    let mut any = false;
    for v in ahead {
        any = true;
        if v < minimum {
            minimum = v;
        }
    }
    any.then(|| speeds[0] - minimum)
}

/// The reasons to keep the model value (empty: the car may climb).
pub struct Reasons<'a> {
    pub a_e2e: f64,
    pub should_stop_e2e: bool,
    /// `modelV2.velocity.t` and `.x`.
    pub plan_times: &'a [f64],
    pub plan_speeds: &'a [f64],
    pub lead_present: bool,
    pub lead_two_present: bool,
    pub capped: bool,
    pub turn_ahead_m: Option<f64>,
    pub v_ego: f64,
    pub standstill: bool,
}

pub fn hold_reasons(r: &Reasons<'_>) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if r.should_stop_e2e || !r.a_e2e.is_finite() || r.a_e2e < MODEL_DECEL_MIN {
        reasons.push("model");
    }
    match model_plan_drop(r.plan_times, r.plan_speeds) {
        None => reasons.push("plan"),
        Some(drop) if drop > PLAN_DROP_MPS => reasons.push("plan"),
        Some(_) => {}
    }
    if r.lead_present || r.lead_two_present {
        reasons.push("lead");
    }
    if r.capped {
        reasons.push("cap");
    }
    if let Some(distance) = r.turn_ahead_m {
        if distance <= r.v_ego.max(0.0) * TURN_TIME_S {
            reasons.push("turn");
        }
    }
    if r.standstill || !r.v_ego.is_finite() || r.v_ego < MIN_MOVING_SPEED_MPS {
        reasons.push("slow");
    }
    reasons
}

#[derive(Clone, Debug, Default)]
pub struct FreeRoadRaise {
    dt: f64,
    pub state: RaiseState,
    wait_s: f64,
    a_raise: Option<f64>,
    pub reasons: Vec<&'static str>,
}

impl FreeRoadRaise {
    pub fn new(dt: f64) -> Self {
        Self {
            dt,
            state: RaiseState::Off,
            wait_s: 0.0,
            a_raise: None,
            reasons: vec!["off"],
        }
    }

    pub fn reset(&mut self) {
        self.state = RaiseState::Off;
        self.wait_s = 0.0;
        self.a_raise = None;
        self.reasons = vec!["off"];
    }

    /// The model candidate: `a_e2e`, or lifted towards the set speed while
    /// raising. `raise_accel` is the personality's value
    /// (`personality::raise_accel`).
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        enabled: bool,
        reason_list: Vec<&'static str>,
        a_e2e: f64,
        v_ego: f64,
        v_cruise: f64,
        raise_accel: f64,
    ) -> f64 {
        if !enabled || !reason_list.is_empty() {
            self.reset();
            self.reasons = if enabled { reason_list } else { vec!["off"] };
            return a_e2e;
        }
        self.reasons = Vec::new();
        if self.state == RaiseState::Off {
            self.state = RaiseState::Waiting;
            self.wait_s = 0.0;
        } else if self.state == RaiseState::Waiting {
            self.wait_s += self.dt;
            if self.wait_s > WAIT_S {
                self.state = RaiseState::Raising;
            }
        }
        if self.state != RaiseState::Raising {
            return a_e2e;
        }
        let left = if v_cruise.is_finite() && v_ego.is_finite() {
            v_cruise - v_ego
        } else {
            0.0
        };
        let target = raise_accel.min(left / SETTLE_TIME_S);
        if target <= 0.0 {
            self.a_raise = None;
            return a_e2e;
        }
        let prev = self.a_raise.unwrap_or(a_e2e);
        self.a_raise = Some(target.min(prev + RAISE_JERK * self.dt));
        a_e2e.max(self.a_raise.unwrap_or(a_e2e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasons(reasons: Vec<&'static str>) -> Vec<&'static str> {
        reasons
    }

    #[test]
    fn a_standstill_or_a_lead_holds_the_model_value() {
        let leads = hold_reasons(&Reasons {
            a_e2e: 0.0,
            should_stop_e2e: false,
            plan_times: &[0., 1., 2.],
            plan_speeds: &[20., 20., 20.],
            lead_present: true,
            lead_two_present: false,
            capped: false,
            turn_ahead_m: None,
            v_ego: 20.,
            standstill: false,
        });
        assert_eq!(leads, vec!["lead"]);
        let standing = hold_reasons(&Reasons {
            a_e2e: 0.0,
            should_stop_e2e: false,
            plan_times: &[0., 1., 2.],
            plan_speeds: &[20., 20., 20.],
            lead_present: false,
            lead_two_present: false,
            capped: false,
            turn_ahead_m: None,
            v_ego: 0.,
            standstill: true,
        });
        assert_eq!(standing, vec!["slow"]);
    }

    #[test]
    fn a_plan_dropping_more_than_three_kph_holds() {
        assert!(model_plan_drop(&[0., 1.], &[20., 19.]).unwrap() > 3.0 / 3.6);
        assert!(model_plan_drop(&[0., 1.], &[20., 19.5]).unwrap() < 3.0 / 3.6);
        assert!(model_plan_drop(&[0.], &[20., 19.]).is_none());
    }

    #[test]
    fn climbs_only_after_three_seconds_at_the_raise_jerk_and_settles_on_cruise() {
        let mut f = FreeRoadRaise::new(0.05);
        // 3 s wait at 0, then raises from 0 towards min(0.7, left/2)
        let mut out;
        let mut steps = 0;
        loop {
            out = f.update(true, vec![], 0.0, 20.0, 30.0, 0.7);
            steps += 1;
            if f.state == RaiseState::Raising {
                break;
            }
            assert_eq!(out, 0.0);
            assert!(steps < 100);
        }
        // the first raise happens after about 3 s and starts at raise jerk 0.6 m/s³
        assert!((60..=62).contains(&steps), "{steps}");
        assert!((out - 0.03).abs() < 1e-9, "{out}");
        out = f.update(true, vec![], 0.0, 20.0, 30.0, 0.7);
        assert!((out - 0.06).abs() < 1e-9, "{out}");
        // near the set speed it fades: left 1 m/s → target 0.5 m/s²
        let mut g = FreeRoadRaise::new(0.05);
        while g.state != RaiseState::Raising {
            g.update(true, vec![], 0.0, 20.0, 30.0, 0.7);
        }
        let mut last = 0.0;
        for _ in 0..200 {
            last = g.update(true, vec![], 0.0, 29.0, 30.0, 0.7);
        }
        assert!((last - 0.5).abs() < 1e-3, "{last}");
        // any reason keeps the model value at once
        assert_eq!(g.update(true, reasons(vec!["lead"]), 0.1, 29.0, 30.0, 0.7), 0.1);
        assert_eq!(g.state, RaiseState::Off);
    }
}
