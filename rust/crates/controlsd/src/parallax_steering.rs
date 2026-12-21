//! carrot-wip `controls/lib/parallax_steering.py`: select only the lateral
//! channel for Parallax and yield it through driver steering, lane changes
//! and turn exits.
use crate::inputs::{CarState, Model, Parallax};

const TURN_LEFT: u16 = 1;
const TURN_RIGHT: u16 = 2;

#[derive(Default)]
pub struct ParallaxSteering {
    pub active: bool,
    turn_sign: i8,
    exit_until: f64,
    hold_until: f64,
}

impl ParallaxSteering {
    pub fn select(
        &mut self,
        now: f64,
        car: &CarState,
        model: &Model,
        action: Option<Parallax>,
        lateral_active: bool,
    ) -> bool {
        self.active = false;
        if !lateral_active {
            self.turn_sign = 0;
            self.exit_until = 0.;
            self.hold_until = 0.;
            return false;
        }
        // Observe even while candidate() rejects the automatic section or a
        // pedal is held. A turn desire can end several seconds before the
        // steering wheel unwinds.
        let turning = matches!(model.meta_desire, TURN_LEFT | TURN_RIGHT);
        if turning {
            self.turn_sign = if model.meta_desire == TURN_LEFT { -1 } else { 1 };
            self.exit_until = now + 6.;
        }
        let changing = model.lane_change_starting || model.lane_change_finishing;
        if car.steering_pressed || changing {
            // Bridge short gaps in steeringPressed and the end of the lane change.
            self.hold_until = self.hold_until.max(now + 0.75);
        }
        let Some(action) = action else {
            return false;
        };
        if !action.steers() {
            return false;
        }
        // Positive curvature turns right. Veto a renewed request into the old
        // turn once the normal path has straightened or points the other way.
        let sign = f64::from(self.turn_sign);
        if !turning
            && now < self.exit_until
            && sign * model.desired_curvature <= 0.
            && sign * action.curvature > 0.003
        {
            self.hold_until = self.hold_until.max(self.exit_until);
        }
        self.active = now >= self.hold_until;
        self.active
    }

    /// Fade the 100 ms filter out before bends. Do not delay a large new
    /// request or filter the first straight samples out of a sharp bend.
    pub fn target(car: &CarState, model: &Model, raw: f64, previous: f64, dt: f64) -> f64 {
        if car.speed <= 20.
            || car.blinker
            || model.lane_change
            || model.meta_desire != 0
        {
            return raw;
        }
        let accel = raw.abs().max(previous.abs()) * car.speed.powi(2);
        let weight = 1f64
            .min((car.speed - 20.) / 2.)
            .min(((0.8 - accel) / 0.4).max(0.));
        raw + weight * (-dt / 0.10).exp() * (previous - raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DT: f64 = 0.01;

    fn frame() -> (ParallaxSteering, CarState, Model, Option<Parallax>) {
        let car = CarState {
            speed: 29.,
            ..CarState::default()
        };
        let mut model = Model::default();
        model.desired_curvature = 0.003;
        let action = Some(Parallax {
            mode: 2,
            section: 0,
            acceleration: 0.,
            curvature: 0.001,
            stop: false,
            frame_time: 0,
        });
        (ParallaxSteering::default(), car, model, action)
    }

    #[test]
    fn normal_steering_through_change_and_release() {
        for mode in [2, 3] {
            for phase in ["starting", "finishing"] {
                let (mut gate, car, mut model, mut action) = frame();
                let action_ref = action.as_mut().unwrap();
                action_ref.mode = mode;
                action_ref.section = 1;
                model.lane_change = false;
                assert!(gate.select(0., &car, &model, action, true));
                if phase == "starting" {
                    model.lane_change = true;
                    model.lane_change_starting = true;
                } else {
                    model.lane_change = true;
                    model.lane_change_finishing = true;
                }
                assert!(!gate.select(0.1, &car, &model, action, true));
                model.lane_change = false;
                model.lane_change_starting = false;
                model.lane_change_finishing = false;
                assert!(!gate.select(0.2, &car, &model, action, true));
                assert!(gate.select(1., &car, &model, action, true));
            }
        }
    }

    #[test]
    fn exit_reversal_and_reset() {
        for (turn, sign) in [(1_u16, -1_f64), (2_u16, 1_f64)] {
            let (mut gate, mut car, mut model, mut action) = frame();
            car.speed = 5.;
            model.meta_desire = turn;
            assert!(!gate.select(1., &car, &model, None, true));
            model.meta_desire = 0;
            let a = action.as_mut().unwrap();
            a.mode = 2;
            model.desired_curvature = sign * 0.012;
            a.curvature = sign * 0.028;
            assert!(gate.select(4., &car, &model, action, true));
            model.desired_curvature = -sign * 0.006;
            assert!(!gate.select(4.1, &car, &model, action, true));
            action.as_mut().unwrap().curvature = 0.;
            assert!(!gate.select(4.4, &car, &model, action, true));
            assert!(gate.select(7.1, &car, &model, action, true));
            model.meta_desire = turn;
            assert!(gate.select(8., &car, &model, action, true));
            assert!(!gate.select(8.1, &car, &model, action, false));
            model.meta_desire = 0;
            action.as_mut().unwrap().curvature = sign * 0.03;
            assert!(gate.select(8.2, &car, &model, action, true));
        }
    }

    #[test]
    fn intervention_without_candidate_and_no_longitudinal_promotion() {
        let (mut gate, mut car, model, mut action) = frame();
        car.steering_pressed = true;
        assert!(!gate.select(0., &car, &model, action, true));
        assert!(!gate.select(1., &car, &model, None, true));
        car.steering_pressed = false;
        assert!(!gate.select(1.5, &car, &model, action, true));
        assert!(gate.select(1.8, &car, &model, action, true));
        action.as_mut().unwrap().mode = 1;
        assert!(!gate.select(2., &car, &model, action, true));
        let a = action.as_mut().unwrap();
        a.mode = 3;
        a.section = 4;
        assert!(!gate.select(3., &car, &model, action, true));
    }

    #[test]
    fn filter_only_on_highway_straights() {
        let (gate, mut car, mut model, _) = frame();
        let raw = 0.0002;
        let filtered = ParallaxSteering::target(&car, &model, raw, 0., DT);
        assert!(filtered > 0. && filtered < raw * 0.11);
        assert_eq!(
            ParallaxSteering::target(&car, &model, -0.003, 0., DT),
            -0.003
        );
        assert_eq!(
            ParallaxSteering::target(&car, &model, raw, -0.003, DT),
            raw
        );
        car.speed = 20.;
        assert_eq!(ParallaxSteering::target(&car, &model, raw, 0., DT), raw);
        car.speed = 29.;
        car.blinker = true;
        assert_eq!(ParallaxSteering::target(&car, &model, raw, 0., DT), raw);
        car.blinker = false;
        model.meta_desire = TURN_RIGHT;
        assert_eq!(ParallaxSteering::target(&car, &model, raw, 0., DT), raw);
        let _ = gate;
    }
}
