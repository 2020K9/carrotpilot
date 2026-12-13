use crate::{
    controller::{Command, Controls},
    inputs::{Inputs, Pose},
};

impl Controls {
    pub fn update_pose(&mut self, input: &Inputs) {
        if let Some(calibration) = input.calibration {
            self.calibration = calibration;
        }
        if let Some(pose) = &input.pose {
            let rotation = openpilot_calibrationd::orientation::rotation(self.calibration);
            self.pose = Some(Pose {
                orientation: openpilot_calibrationd::orientation::compose(
                    pose.orientation,
                    self.calibration,
                ),
                angular: std::array::from_fn(|i| {
                    rotation[0][i] * pose.angular[0]
                        + rotation[1][i] * pose.angular[1]
                        + rotation[2][i] * pose.angular[2]
                }),
            });
        }
    }
    pub fn feedback(&mut self, input: &Inputs, command: &Command) {
        // `latActive` is what the card steers on, and AlwaysLateral holds it on
        // while selfdrive is disengaged (54 % of the d6 drive). Gating this on
        // `selfdrive.active` left `safety_limited` at the last engaged frame's
        // value for whole AlwaysLateral stretches, while the PID anti-windup
        // (`lateral_torque` step.freeze) and the PIF saturation gate both read
        // it: a real torque limit there went unnoticed, and an old one was
        // reported as current. A frame that asked for no steering has no
        // request to be followed either, so it clears the flag instead of
        // carrying a value across.
        self.safety_limited = command.lateral
            && if self.config.meb() {
                (f64::from(command.curvature) - input.output_curvature).abs()
                    * input.car.speed.powi(2)
                    > 0.1
            } else if self.config.angle {
                (f64::from(command.angle) - input.output_angle).abs() > 3.
            } else {
                torque_limited(f64::from(command.torque), input.output_torque)
            };
    }
}

/// The card answered a different torque than it was asked for. `carOutput` is
/// one frame behind the request it answers, so a ramp at the card's own rate
/// limit also shows up here; that is the same signal the engaged loop has
/// always used, kept unchanged on purpose.
pub fn torque_limited(request: f64, output: f64) -> bool {
    (request - output).abs() > 1e-2
}

#[cfg(test)]
mod tests {
    use super::torque_limited;

    #[test]
    fn a_card_that_follows_is_not_limited() {
        assert!(!torque_limited(0.5, 0.5));
        assert!(!torque_limited(0.5, 0.495));
    }

    #[test]
    fn a_card_cutting_the_request_is_limited() {
        assert!(torque_limited(1.0, 0.47));
        assert!(torque_limited(-0.8, -0.1));
    }
}
