//! carrot-wip `openpilot/selfdrive/controls/lib/queue_follow.py`: short-gap
//! queue comfort preferences. Never generates a launch or cancels a stop.
use crate::car_state::CarState;
use crate::lead::Lead;

#[derive(Clone, Debug, Default)]
pub struct QueueFollow {
    track: i32,
    last_time: Option<f64>,
    distance: f64,
    slow_time: f64,
    relief: f64,
}

pub struct Input<'a> {
    pub car: &'a CarState,
    pub lead: &'a Lead,
    pub now: f64,
    pub stop_distance: f64,
    pub enabled: bool,
    pub stopping: bool,
}

impl QueueFollow {
    pub fn reset(&mut self) {
        self.track = -1;
        self.last_time = None;
        self.distance = 0.;
        self.slow_time = 0.;
        self.relief = 0.;
    }

    /// Return the rolling comfort distance adjustment in metres.
    pub fn update(&mut self, input: &Input<'_>) -> f64 {
        let cs = input.car;
        let lead = input.lead;
        let now = input.now;
        let stop_distance = input.stop_distance;
        let finite = [cs.v_ego, cs.a_ego, lead.v_lead, lead.v_rel, lead.a_lead_k, lead.d_rel, stop_distance, now]
            .iter()
            .all(|x| x.is_finite());
        if !input.enabled
            || !lead.status
            || !lead.radar
            || lead.radar_track_id < 0
            || !finite
            || !(now > 0.)
            || cs.gas_pressed
            || cs.brake_pressed
            || cs.soft_hold_active != 0
            || cs.brake_hold_active
            || cs.parking_brake
            || !cs.can_valid
            || !(-0.1 <= cs.v_ego && cs.v_ego < 2.3)
            || !(0. < lead.d_rel && lead.d_rel < 12.)
            || !(stop_distance > 0.)
        {
            self.reset();
            return 0.;
        }

        let mut dt = self.last_time.map_or(0., |last| now - last);
        if self.track != lead.radar_track_id
            || !(0. < dt && dt <= 0.15)
            || (lead.d_rel - self.distance - lead.v_rel * dt).abs() > 0.45
        {
            self.reset();
            self.track = lead.radar_track_id;
            dt = 0.;
        }
        self.last_time = Some(now);
        self.distance = lead.d_rel;
        self.slow_time += dt;
        if input.stopping || cs.standstill {
            self.relief = 0.;
            return 0.;
        }

        // Distinguish sustained crawling from the last metres of a faster
        // approach. Change only the lead cost. Do not spend this preference on
        // a stopped object, hard braking, a short gap, or when closing
        // appreciably.
        let v = cs.v_ego;
        if self.slow_time < 2.
            || v <= 0.1
            || lead.v_lead <= 0.1
            || lead.v_lead > 2.5
            || cs.a_ego < -0.6
            || lead.a_lead_k < -0.5
            || lead.v_rel < -0.45
        {
            self.relief = 0.;
        } else {
            let weight = 1.0_f64
                .min((v - 0.1) / 0.3)
                .min((2.3 - v) / 1.3)
                .min((lead.v_lead - 0.1) / 0.3);
            let target = (0.5 * weight)
                .min(stop_distance - 4.5)
                .min(lead.d_rel - stop_distance + lead.v_rel.min(0.));
            self.relief = 0_f64.max((self.relief + 0.25 * dt).min(target));
        }
        self.relief
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(state: &mut QueueFollow, tick: u32) -> f64 {
        let car = CarState {
            v_ego: 0.7,
            a_ego: 0.,
            can_valid: true,
            ..CarState::default()
        };
        let lead = Lead {
            status: true,
            radar: true,
            radar_track_id: 3,
            d_rel: 6.,
            v_lead: 0.7,
            ..Lead::default()
        };
        state.update(&Input {
            car: &car,
            lead: &lead,
            now: 1. + f64::from(tick) * 0.05,
            stop_distance: 5.3,
            enabled: true,
            stopping: false,
        })
    }

    #[test]
    fn sustained_crawl_builds_bounded_relief_and_withdraws() {
        let mut state = QueueFollow::default();
        for i in 0..90 {
            sample(&mut state, i);
        }
        assert!((sample(&mut state, 90) - 0.5).abs() < 1e-9);
        let car = CarState {
            v_ego: 0.7,
            a_ego: 0.,
            can_valid: true,
            ..CarState::default()
        };
        let lead = Lead {
            status: true,
            radar: true,
            radar_track_id: 3,
            d_rel: 6.,
            v_lead: 0.7,
            ..Lead::default()
        };
        let out = state.update(&Input {
            car: &car,
            lead: &lead,
            now: 1. + 91. * 0.05,
            stop_distance: 5.3,
            enabled: true,
            stopping: true,
        });
        assert_eq!(out, 0.);
    }
}
