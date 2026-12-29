use super::{obstacles::Obstacles, trajectory, Input, LongitudinalMpc, MpcSource, PlannerMode, TIMES};
use crate::gap_recovery::{GapForecast, GapSample};
use openpilot_control_policy::math::{interp, maximum};

pub(super) const LEAD_DANGER_FACTOR: f64 = 0.8;
pub(super) const MOVING_LEAD_DANGER_MAX: f64 = 0.9;

/// ajouatom b28a989aa: the solver compares gap + E with factor * S; protect
/// 80% of the physical following distance S - E by adding (1 - factor) * E / S
/// per prediction node, capped at MOVING_LEAD_DANGER_MAX. Fades in with the
/// measured closing speed between 0.1 and 0.8 m/s.
pub(super) fn moving_lead_danger_factors(
    lead_speeds: &[f64; 13],
    safe_distances: &[f64; 13],
    v_rel: f64,
) -> [f64; 13] {
    let closing = interp(-v_rel, &[0.1, 0.8], &[0., 1.]).unwrap_or(0.);
    std::array::from_fn(|i| {
        let speed = lead_speeds[i];
        let safe = safe_distances[i];
        let equivalent = trajectory::stopped_equivalence(speed);
        let valid = speed > 0.
            && equivalent.is_finite()
            && safe > 0.
            && safe.is_finite();
        let ratio = if valid { equivalent / safe } else { 0. };
        let increase = ((1. - LEAD_DANGER_FACTOR) * ratio)
            .min(MOVING_LEAD_DANGER_MAX - LEAD_DANGER_FACTOR);
        LEAD_DANGER_FACTOR + closing * increase
    })
}

impl LongitudinalMpc {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gaps(
        &mut self,
        input: &Input<'_>,
        mode: PlannerMode,
        following: f64,
        trajectories: &[[[f64; 2]; 13]; 2],
        physical: &[[f64; 2]; 13],
        obstacles: &Obstacles,
        rolling_relief: f64,
        moving_lead_enabled: bool,
    ) -> ([[f64; 2]; 13], bool) {
        let speed = self.initial[1];
        let predicted_speed = self
            .x
            .map(|row| trajectory::numpy_max_zero(row[1] + speed - self.x[0][1]));
        self.gap_predicted_speed = predicted_speed;
        let mut integral = 0.;
        let mut previous_time = 0.;
        let predicted_distance: [f64; 13] = std::array::from_fn(|i| {
            let velocity = if i == 0 {
                predicted_speed[0]
            } else {
                (predicted_speed[i] + predicted_speed[i - 1]) * 0.5
            };
            integral += (TIMES[i] - previous_time) * velocity;
            previous_time = TIMES[i];
            integral
        });
        self.gap_margins.fill([0.; 2]);
        let mut reliefs = [[0.; 2]; 13];
        let mut queue_trial = false;
        let stop_distance = input.carrot.config.stop_distance;
        let tesla_stop_active = input
            .tesla_stop_distance
            .is_some_and(|d| !input.reset && d.is_finite() && (0. ..255.).contains(&d));
        let gap_safe_distance: [f64; 13] = std::array::from_fn(|i| {
            trajectory::safe_distance(
                predicted_speed[i],
                following,
                input.carrot.comfort_brake,
                stop_distance,
            )
        });
        let lead_one = &input.radar.lead_one;
        if moving_lead_enabled
            && mode == PlannerMode::Acc
            && !input.reset
            && !tesla_stop_active
            && self.source == MpcSource::Lead0
            && input.track_frames[0] >= 3
            && lead_one.status
            && lead_one.radar
            && lead_one.radar_track_id >= 0
            && lead_one.v_lead > 0.
            && lead_one.v_lead.is_finite()
            && lead_one.v_rel.is_finite()
            && lead_one.v_rel < 0.
            && !input.carrot.lane_change_active
            && !input.carrot.lane_change_gap.active
        {
            // Never tighten a cruise, signal, secondary lead or relieved
            // cutout constraint when the limiting obstacle changes within the
            // horizon.
            let factors =
                moving_lead_danger_factors(&trajectories[0].map(|row| row[1]), &gap_safe_distance, lead_one.v_rel);
            for i in 0..13 {
                let lead_0_follow_obstacle = obstacles.rows[i][0];
                let primary = lead_0_follow_obstacle == physical[i][0]
                    && physical[i][0]
                        < obstacles.rows[i][1].min(obstacles.rows[i][2]).min(obstacles.rows[i][3]);
                if primary {
                    self.parameters[i][5] = factors[i];
                }
            }
        }
        self.danger_factor = self.parameters[0][5];
        for (index, lead) in [&input.radar.lead_one, &input.radar.lead_two]
            .into_iter()
            .enumerate()
        {
            let eligible = mode == PlannerMode::Acc
                && input.gap_enabled
                && !input.reset
                && !input.carrot.lane_change_active
                && input.track_frames[index] >= 3
                && lead.status
                && lead.radar;
            self.gap_states[index].update(GapSample {
                level: input.carrot.lead_response,
                track_id: lead.radar_track_id,
                enabled: eligible,
                dt: self.dt,
                ego_speed: speed,
                lead_speed: if eligible { lead.v_lead } else { 0. },
                relative_speed: if eligible { lead.v_rel } else { 0. },
                distance: if eligible { lead.d_rel } else { 0. },
                desired_distance: self.base_desired_distances[index],
                base_tf: following,
                stop_distance: input.carrot.config.stop_distance,
            });
            let lead_speeds = trajectories[index].map(|row| row[1]);
            let distances =
                std::array::from_fn(|i| trajectories[index][i][0] - predicted_distance[i]);
            let desired = std::array::from_fn(|i| {
                trajectory::desired_distance(
                    predicted_speed[i],
                    lead_speeds[i],
                    following,
                    input.carrot.comfort_brake,
                    input.carrot.config.stop_distance,
                )
            });
            let margins = self.gap_states[index].margins(GapForecast {
                level: input.carrot.lead_response,
                times: &TIMES,
                ego_speeds: &predicted_speed,
                lead_speeds: &lead_speeds,
                base_tf: following,
                stop_distance: input.carrot.config.stop_distance,
                lead_distances: Some(&distances),
                desired_distances: Some(&desired),
            });
            let danger = std::array::from_fn(|i| {
                physical[i][index]
                    - predicted_distance[i]
                    - self.parameters[i][5]
                        * trajectory::safe_distance(
                            predicted_speed[i],
                            following,
                            input.carrot.comfort_brake,
                            input.carrot.config.stop_distance,
                        )
            });
            let comfort = &mut self.comfort_states[index];
            comfort.update(crate::braking_gap::Observation {
                enabled: eligible,
                track_id: lead.radar_track_id,
                dt: self.dt,
                distance: if eligible { lead.d_rel } else { 0. },
                relative_speed: if eligible { lead.v_rel } else { 0. },
            });
            let mut relief = comfort.comfort_relief(crate::braking_gap::ComfortInput {
                dt: self.dt,
                enabled: eligible && margins[0] <= 0.01,
                base_tf: following,
                ego_speeds: &predicted_speed,
                lead_speeds: &lead_speeds,
                lead_accel: if eligible { lead.a_lead_k } else { 0. },
                physical_gaps: &distances,
                danger_margins: &danger,
                times: &TIMES,
                stop_distance: input.carrot.config.stop_distance,
            });
            if index == 0
                && eligible
                && rolling_relief > 0.
                && rolling_relief <= 0.5
                && !tesla_stop_active
                && 0.1 < speed
                && speed < 2.3
                && 0.1 < lead.v_lead
                && lead.v_lead <= 2.5
                && lead.v_rel >= -0.45
                && stop_distance >= 4.5 + rolling_relief
                && matches!(self.source, MpcSource::Lead0 | MpcSource::Cruise)
                && input.carrot.lead_response == 5
                && relief.iter().all(|v| *v == 0.)
                && !input.radar.lead_two.status
                && (0..13).all(|i| obstacles.rows[i][0] == physical[i][0])
            {
                // Only shift the soft distance residual, never the obstacle or
                // danger constraint. Spend no more than the predicted reserve
                // and fade out within three seconds.
                let reserve: [f64; 13] =
                    std::array::from_fn(|i| (distances[i] - stop_distance).min(danger[i] - 0.5));
                let near_ok = TIMES
                    .iter()
                    .zip(reserve)
                    .filter(|(time, _)| **time <= 3.)
                    .all(|(_, value)| value >= 0.);
                if reserve.iter().all(|v| v.is_finite()) && near_ok {
                    relief = std::array::from_fn(|i| {
                        rolling_relief.min(reserve[i].max(0.)) * (3. - TIMES[i]).clamp(0., 1.)
                    });
                    queue_trial = relief.iter().any(|v| *v != 0.);
                }
            }
            for (i, margin) in margins.into_iter().enumerate() {
                self.gap_margins[i][index] = margin - relief[i];
                reliefs[i][index] = relief[i];
            }
        }
        self.displayed_gap(input, physical, obstacles);
        self.gap_reference(&predicted_speed, obstacles);
        (reliefs, queue_trial)
    }

    pub(super) fn displayed_gap(
        &mut self,
        input: &Input<'_>,
        physical: &[[f64; 2]; 13],
        obstacles: &Obstacles,
    ) {
        let preferred: [f64; 2] =
            std::array::from_fn(|index| obstacles.rows[0][index] - self.gap_margins[0][index]);
        let statuses = [input.radar.lead_one.status, input.radar.lead_two.status];
        let valid: [bool; 2] = std::array::from_fn(|i| {
            statuses[i]
                && preferred[i].is_finite()
                && self.base_desired_distances[i].is_finite()
                && physical[0][i].is_finite()
        });
        self.desired_distance = if valid.iter().any(|v| *v) {
            let selected = trajectory::argmin(&std::array::from_fn::<_, 2, _>(|i| {
                if valid[i] {
                    preferred[i]
                } else {
                    f64::INFINITY
                }
            }));
            let relief = physical[0][selected] - obstacles.rows[0][selected];
            maximum(
                0.,
                self.base_desired_distances[selected] + self.gap_margins[0][selected] + relief,
            )
        } else {
            0.
        };
    }

    pub(super) fn gap_reference(&mut self, predicted_speed: &[f64; 13], obstacles: &Obstacles) {
        for (i, speed) in predicted_speed.iter().enumerate() {
            let mut preferred = obstacles.rows[i];
            for (column, value) in preferred[..2].iter_mut().enumerate() {
                *value -= self.gap_margins[i][column];
            }
            let shift = trajectory::numpy_min(&obstacles.rows[i][..obstacles.columns])
                - trajectory::numpy_min(&preferred[..obstacles.columns]);
            self.reference[i][0] = shift / (trajectory::numpy_max_zero(*speed) + 10.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{moving_lead_danger_factors, LEAD_DANGER_FACTOR, MOVING_LEAD_DANGER_MAX};

    #[test]
    fn moving_lead_danger_factors_fade_in_and_cap_at_090() {
        let speeds = [10.0; 13];
        let safe = [20.0; 13];
        let stopped = moving_lead_danger_factors(&speeds, &safe, 0.0);
        assert!(stopped.iter().all(|f| (*f - LEAD_DANGER_FACTOR).abs() < 1e-12));
        let half = moving_lead_danger_factors(&speeds, &safe, -0.45);
        let full = moving_lead_danger_factors(&speeds, &safe, -0.8);
        assert!(half.iter().all(|f| *f > LEAD_DANGER_FACTOR && *f < *full.first().unwrap()));
        // E = 10^2/(2*2.5) = 20, S = 20 -> ratio 1 -> increase capped at 0.1.
        assert!(full.iter().all(|f| (*f - MOVING_LEAD_DANGER_MAX).abs() < 1e-12));
    }

    #[test]
    fn moving_lead_danger_factors_ignore_nonpositive_or_invalid_nodes() {
        let mut speeds = [10.0; 13];
        let mut safe = [20.0; 13];
        speeds[0] = 0.0;
        safe[1] = f64::NAN;
        safe[2] = 0.0;
        let factors = moving_lead_danger_factors(&speeds, &safe, -1.0);
        assert_eq!(factors[0], LEAD_DANGER_FACTOR);
        assert!(factors[1].is_nan() || factors[1] == LEAD_DANGER_FACTOR);
        assert_eq!(factors[2], LEAD_DANGER_FACTOR);
        assert!((factors[3] - MOVING_LEAD_DANGER_MAX).abs() < 1e-12);
    }
}
