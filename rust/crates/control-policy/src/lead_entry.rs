//! carrot-wip `openpilot/selfdrive/carrot/lead_entry.py`: a stable closing
//! lead may request an automatic cruise engagement (card) and shape the first
//! PID handover once longitudinal control becomes active (controlsd).

pub const CRAWL_LIMIT: f64 = 3.0;
pub const MAX_ENTRY_BRAKE: f64 = 0.35;

#[derive(Clone, Copy, Debug, Default)]
pub struct CarState {
    pub v_ego: f64,
    pub a_ego: f64,
    pub can_valid: bool,
    pub drive: bool,
    pub cruise_available: bool,
    pub cruise_standstill: bool,
    pub gas_pressed: bool,
    pub brake_pressed: bool,
    pub standstill: bool,
    pub brake_hold_active: bool,
    pub parking_brake: bool,
    pub soft_hold_active: bool,
    pub stock_aeb: bool,
    pub stock_fcw: bool,
    pub acc_faulted: bool,
    pub door_open: bool,
    pub seatbelt_unlatched: bool,
    pub carrot_cruise: bool,
    pub left_blinker: bool,
    pub right_blinker: bool,
    pub steering_pressed: bool,
    pub button_events: bool,
    pub steering_angle_deg: f64,
    pub activate_cruise: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct RadarLead {
    pub status: bool,
    pub radar: bool,
    pub radar_track_id: i32,
    pub model_prob: f64,
    pub y_rel: f64,
    pub a_lead_k: f64,
    pub v_lead: f64,
    pub v_rel: f64,
    pub d_rel: f64,
}

impl Default for RadarLead {
    fn default() -> Self {
        Self {
            status: false,
            radar: false,
            radar_track_id: -1,
            model_prob: 0.,
            y_rel: 0.,
            a_lead_k: 0.,
            v_lead: 0.,
            v_rel: 0.,
            d_rel: 0.,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RadarErrors {
    pub can_error: bool,
    pub radar_fault: bool,
    pub wrong_config: bool,
    pub radar_unavailable_temporary: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Radar {
    pub lead: RadarLead,
    pub lead_two_status: bool,
    pub cut_in_risk_status: bool,
    pub leads_cut_in: bool,
    pub errors: RadarErrors,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanSource {
    #[default]
    Other,
    Lead0,
    Cruise,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Plan {
    pub desired_distance: f64,
    pub source: PlanSource,
    pub x_state: i32,
    pub signal_assist_action: i32,
    pub signal_observation_color: u8,
    pub should_stop: bool,
    pub fcw: bool,
}

/// Estimate demand at a stable lead. Observing a pedal override never permits
/// actuation. `moving` is the low-speed automatic engagement, otherwise the
/// standstill/crawl entry used by the cruise observer.
pub fn entry_accel(
    cs: &CarState,
    radar: &Radar,
    plan: &Plan,
    moving: bool,
    observing: bool,
) -> Option<f64> {
    let lead = &radar.lead;
    let errors = &radar.errors;
    if moving {
        // The planner already accounts for speed, TF and relative braking
        // distance. Do not extend the low-speed auto-engage threshold to
        // highway distances.
        if !(CRAWL_LIMIT <= cs.v_ego
            && cs.v_ego <= 40.
            && -0.4 < cs.a_ego
            && cs.a_ego < 1.5
            && 4. < lead.d_rel
            && lead.d_rel <= 120.
            && -12. < lead.v_rel
            && lead.v_rel < -0.45
            && 4. < plan.desired_distance
            && plan.desired_distance <= 150.
            && matches!(plan.source, PlanSource::Lead0 | PlanSource::Cruise))
        {
            return None;
        }
    } else if !(0.8 < cs.v_ego
        && cs.v_ego < CRAWL_LIMIT
        && -0.4 < cs.a_ego
        && cs.a_ego < 0.8
        && 4. < lead.d_rel
        && lead.d_rel < 8.
        && -3. < lead.v_rel
        && lead.v_rel < -0.45
        && plan.source == PlanSource::Lead0)
    {
        return None;
    }
    if !(cs.can_valid
        && cs.drive
        && cs.cruise_available
        && !cs.cruise_standstill
        && (!cs.gas_pressed || (moving && observing))
        && !(cs.brake_pressed
            || cs.standstill
            || cs.brake_hold_active
            || cs.parking_brake
            || cs.soft_hold_active
            || cs.stock_aeb
            || cs.stock_fcw
            || cs.acc_faulted
            || cs.door_open
            || cs.seatbelt_unlatched
            || cs.carrot_cruise
            || cs.left_blinker
            || cs.right_blinker
            || cs.steering_pressed
            || cs.button_events)
        && cs.steering_angle_deg.abs() < 15.
        && plan.x_state == 0
        && plan.signal_assist_action == 0
        && !matches!(plan.signal_observation_color, 1 | 3)
        && !plan.should_stop
        && !plan.fcw
        && !(errors.can_error
            || errors.radar_fault
            || errors.wrong_config
            || errors.radar_unavailable_temporary)
        && !(radar.lead_two_status || radar.cut_in_risk_status || radar.leads_cut_in)
        && lead.status
        && lead.radar
        && lead.radar_track_id >= 0
        && (0.9..=1.).contains(&lead.model_prob)
        && lead.y_rel.abs() < 0.6
        && -3. < lead.a_lead_k
        && lead.a_lead_k < -0.25
        && 0. <= lead.v_lead
        && lead.v_lead < cs.v_ego
        && (lead.v_lead - cs.v_ego - lead.v_rel).abs() < 0.5)
    {
        return None;
    }

    // Project the gap and closing speed over the handover. Stop integrating a
    // decelerating lead at zero velocity. Never extrapolate a reversing lead.
    let horizon: f64 = 0.45;
    let closing = -lead.v_rel;
    let travel_time = horizon.min(lead.v_lead / -lead.a_lead_k);
    let lost = closing * horizon
        - lead.a_lead_k * travel_time * (horizon - 0.5 * travel_time);
    let predicted_closing = cs.v_ego.min(closing - lead.a_lead_k * travel_time);
    let boundary = if moving {
        plan.desired_distance
    } else {
        4. + (cs.v_ego.powi(2) + predicted_closing.powi(2)) / 3.
    };
    if lead.d_rel - lost >= boundary {
        return None;
    }
    Some(-MAX_ENTRY_BRAKE.min(closing.powi(2) / (2. * (lead.d_rel - 4.))))
}

/// One observer per process. The card requests engagement, controlsd never does.
#[derive(Clone, Debug, Default)]
pub struct LeadEntryPreview {
    controller: bool,
    track: i32,
    moving: bool,
    distance: f64,
    first: Option<f64>,
    last: Option<f64>,
    request: Option<f64>,
    start: Option<f64>,
    accel: Option<f64>,
}

impl LeadEntryPreview {
    pub fn new(controller: bool) -> Self {
        Self {
            controller,
            track: -1,
            ..Self::default()
        }
    }

    pub fn clear(&mut self) {
        self.track = -1;
        self.moving = false;
        self.distance = 0.;
        self.first = None;
        self.last = None;
        self.request = None;
        self.start = None;
        self.accel = None;
    }

    /// `fresh`: radarState and longitudinalPlan both alive, valid and within
    /// 120 ms (the caller's `entry_fresh`). `radar_stamp_ns`: radarState
    /// logMonoTime in nanoseconds.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        cs: &CarState,
        radar: &Radar,
        plan: &Plan,
        radar_stamp_ns: u64,
        now: f64,
        fresh: bool,
        allowed: bool,
        active: bool,
    ) -> Option<f64> {
        if !allowed || !fresh {
            self.clear();
            return None;
        }
        let moving = self.controller && cs.v_ego >= CRAWL_LIMIT;
        let accel = entry_accel(cs, radar, plan, moving, !active);
        let stamp = radar_stamp_ns as f64;
        let track = radar.lead.radar_track_id;
        let Some(accel) = accel else {
            self.clear();
            return None;
        };
        if stamp <= 0. {
            self.clear();
            return None;
        }
        if let Some(last) = self.last {
            if stamp < last {
                self.clear();
                return None;
            }
        }
        let dt = self.last.map_or(0., |last| (stamp - last) * 1e-9);
        let lead = &radar.lead;
        if self.track != track
            || self.moving != moving
            || self.last.is_none()
            || dt > 0.12
            || (lead.d_rel - self.distance - lead.v_rel * dt).abs() > 0.6
        {
            self.clear();
            if active {
                return None;
            }
            self.track = track;
            self.first = Some(stamp);
            self.moving = moving;
        }
        self.last = Some(stamp);
        self.distance = lead.d_rel;
        if !active {
            if self.start.is_some() {
                self.clear();
                return None;
            }
            // A repeated radar packet cannot establish a track.
            let first = self.first.unwrap_or(stamp);
            self.accel = (stamp - first >= 90_000_000.).then_some(accel);
            if self.accel.is_some() && cs.activate_cruise > 0 {
                self.request = Some(now);
            }
            // The controller can only consume a preview on an actual OFF -> ON edge.
            return if self.controller { None } else { self.accel };
        }

        // Bridge only the initial reset samples following an actual request.
        if (moving || cs.activate_cruise > 0) && self.start.is_none() {
            self.request = Some(now);
        }
        let Some(request) = self.request else {
            self.clear();
            return None;
        };
        if self.accel.is_none() || (self.start.is_none() && !(0. ..=0.10).contains(&(now - request))) {
            self.clear();
            return None;
        }
        if self.start.is_none() {
            self.start = Some(now);
        }
        let elapsed = now - self.start.unwrap_or(now);
        if !(0. ..0.30).contains(&elapsed) {
            self.clear();
            return None;
        }
        // Only the preview ramps in and out. A stronger normal command always wins.
        Some(
            self.accel
                .unwrap_or(accel)
                .max(accel)
                .max(-2. * (elapsed + 0.01))
                .max(-3.5 * (0.30 - elapsed)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> (CarState, Radar, Plan) {
        let cs = CarState {
            can_valid: true,
            v_ego: 1.9,
            a_ego: 0.15,
            drive: true,
            cruise_available: true,
            ..CarState::default()
        };
        let lead = RadarLead {
            status: true,
            radar: true,
            radar_track_id: 38,
            model_prob: 0.99,
            d_rel: 6.05,
            v_rel: -1.0,
            v_lead: 0.9,
            a_lead_k: -0.58,
            ..RadarLead::default()
        };
        let radar = Radar {
            lead,
            ..Radar::default()
        };
        let plan = Plan {
            source: PlanSource::Lead0,
            ..Plan::default()
        };
        (cs, radar, plan)
    }

    #[test]
    fn handover_requires_request_and_expires() {
        let (mut cs, radar, plan) = scene();
        let mut state = LeadEntryPreview::new(false);
        let mut value = None;
        for (i, now) in [1.0, 1.05, 1.10].into_iter().enumerate() {
            let stamp = (now * 1e9) as u64 - 1_000_000;
            value = state.update(&cs, &radar, &plan, stamp, now, true, true, false);
            if i < 2 {
                assert!(value.is_none());
            }
        }
        assert!((value.unwrap() + 1. / 4.1).abs() < 1e-9);
        let stamp = (1.11 * 1e9) as u64 - 1_000_000;
        assert!(state.update(&cs, &radar, &plan, stamp, 1.11, true, true, true).is_none());

        // Arm again, request engagement with the real edge.
        let mut state = LeadEntryPreview::new(false);
        for now in [1.0, 1.05, 1.10] {
            let stamp = (now * 1e9) as u64 - 1_000_000;
            state.update(&cs, &radar, &plan, stamp, now, true, true, false);
        }
        cs.activate_cruise = 1;
        let stamp = (1.11 * 1e9) as u64 - 1_000_000;
        assert!((state.update(&cs, &radar, &plan, stamp, 1.11, true, true, true).unwrap() + 0.02).abs() < 1e-9);
        cs.activate_cruise = 0;
        for i in 1..32 {
            let now = 1.11 + f64::from(i) * 0.01;
            let stamp = (now * 1e9).round() as u64 - 1_000_000;
            let val = state.update(&cs, &radar, &plan, stamp, now, true, true, true);
            if i < 30 {
                let v = val.unwrap();
                assert!((-0.35..0.).contains(&v), "{i}: {v}");
            }
            if i > 30 {
                assert!(val.is_none(), "{i}");
            }
        }
    }

    #[test]
    fn rejects_unstable_or_unsafe_inputs() {
        let (cs, radar, plan) = scene();
        assert!(entry_accel(&cs, &radar, &plan, false, false).is_some());
        let mut bad = radar;
        bad.lead.radar_track_id = -1;
        assert!(entry_accel(&cs, &bad, &plan, false, false).is_none());
        let mut bad = radar;
        bad.cut_in_risk_status = true;
        assert!(entry_accel(&cs, &bad, &plan, false, false).is_none());
        let mut bad = plan;
        bad.source = PlanSource::Cruise;
        assert!(entry_accel(&cs, &radar, &bad, false, false).is_none());
        let mut cs2 = cs;
        cs2.gas_pressed = true;
        assert!(entry_accel(&cs2, &radar, &plan, false, false).is_none());
        cs2.v_ego = 20.;
        assert!(entry_accel(&cs2, &radar, &plan, true, true).is_none());
    }
}
