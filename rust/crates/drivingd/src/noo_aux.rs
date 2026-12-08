//! NOO auxiliary head → traffic light and stop line (`nooAux`, every model frame).
//!
//! A model exported with `noo_aux` (training PC `noo/export_noo.py` + `noo/train_noo_aux.py`)
//! appends 17 raw values to its outputs, all from the current frame's vision features and
//! the NOO input vector:
//!
//! | index | value |
//! |---|---|
//! | 0-4 | logits: light visible, red, green, yellow, left arrow |
//! | 5 | light box height / crop height (nearer = larger) |
//! | 6, 7 | stop line visible logit, distance / 50 m |
//! | 8, 9 | crosswalk visible logit, distance / 50 m |
//! | 10-16 | logits: left solid, left dashed, right solid, right dashed, left yellow, right yellow, blue |
//!
//! The light is the model's colour (visible and colour probabilities at least 0.5), held for
//! [`LIGHT_HOLD_S`] over single dropped frames, then the route turn rules: with a left turn or
//! U-turn ahead a red with the left arrow on is green, with a right turn ahead there is no
//! light (Korean right turns are the driver's).  The stop line is dead-reckoned with the car
//! speed between sightings and kept until [`LOST_AFTER_M`] of driving without one, so it
//! survives the line passing under the bonnet and a long stop.  plannerd's stop-line
//! constraint (`tesla_traffic_stop.rs`, NooSignalStop) reads this.
use crate::{noo, Error};
use openpilot_cereal::log_capnp::event;
use openpilot_modeld::prediction::NOO_AUX_LEN;

pub const NONE: u8 = 0;
pub const RED: u8 = 1;
pub const GREEN: u8 = 2;
pub const YELLOW: u8 = 3;
/// A colour survives this long without a confident frame.
pub const LIGHT_HOLD_S: f64 = 0.5;
/// Driving this far without seeing the stop line drops it.
pub const LOST_AFTER_M: f64 = 40.;
/// Model stop-line distances outside this range are not used (labels reach about 60 m).
pub const STOP_RANGE_M: [f64; 2] = [1., 80.];
/// A sighting this far from the track (or 25 %) is an outlier; three in a row restart it.
pub const STOP_TOLERANCE_M: f64 = 5.;
pub const STOP_GAIN: f64 = 0.3;
/// Turn guidance this close changes the light (left, right).
pub const TURN_RANGE_M: [i32; 2] = [150, 100];
/// Guidance older than this is forgotten.
pub const TURN_MAX_AGE_S: f64 = 2.;

fn sigmoid(x: f32) -> f32 {
    1. / (1. + (-x).exp())
}

/// -1 left turn or U-turn within 150 m, +1 right turn within 100 m, else 0.
pub fn turn(inputs: &noo::Inputs) -> i8 {
    let Some(g) = inputs.navi.as_ref().and_then(|n| n.current) else {
        return 0;
    };
    match noo::turn_class(g.turn_type) {
        1 | 5 if (0..=TURN_RANGE_M[0]).contains(&g.distance_m) => -1,
        2 if (0..=TURN_RANGE_M[1]).contains(&g.distance_m) => 1,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Output {
    /// After the hold and the turn rules.
    pub light: u8,
    /// This frame's model colour.
    pub model_light: u8,
    /// Visible, red, green, yellow, left arrow.
    pub probs: [f32; 5],
    pub stop_prob: f32,
    pub stop_model_m: f32,
    pub stop_m: Option<f64>,
    pub stop_age_s: f64,
    pub crosswalk_prob: f32,
    pub crosswalk_m: f32,
    pub turn: i8,
}

#[derive(Debug, Default)]
pub struct Filter {
    last_now: Option<f64>,
    stop_m: Option<f64>,
    seen_at: f64,
    since_seen_m: f64,
    outliers: u32,
    light: u8,
    light_at: f64,
    turn: i8,
    turn_at: f64,
}

impl Filter {
    pub fn set_turn(&mut self, turn: i8, now: f64) {
        self.turn = turn;
        self.turn_at = now;
    }

    pub fn update(&mut self, aux: &[f32; NOO_AUX_LEN], v_ego: f64, now: f64) -> Output {
        let dt = self.last_now.map_or(0., |last| now - last);
        self.last_now = Some(now);
        let v = if v_ego.is_finite() { v_ego.max(0.) } else { 0. };
        if !(0. ..=0.5).contains(&dt) {
            // A clock jump or a long gap (model restart): nothing carried over.
            self.stop_m = None;
            self.light = NONE;
        }
        let step = v * dt.clamp(0., 0.2);
        if let Some(d) = self.stop_m.as_mut() {
            *d -= step;
        }
        self.since_seen_m += step;

        let probs: [f32; 5] = std::array::from_fn(|i| sigmoid(aux[i]));
        let stop_prob = sigmoid(aux[6]);
        let stop_model_m = aux[7] * 50.;
        let seen = f64::from(stop_model_m);
        if stop_prob >= 0.5
            && seen.is_finite()
            && (STOP_RANGE_M[0]..STOP_RANGE_M[1]).contains(&seen)
        {
            self.stop_m = Some(match self.stop_m {
                Some(d) if (seen - d).abs() <= STOP_TOLERANCE_M.max(0.25 * d.abs()) => {
                    self.outliers = 0;
                    d + STOP_GAIN * (seen - d)
                }
                Some(d) if self.outliers < 2 => {
                    self.outliers += 1;
                    d
                }
                _ => {
                    self.outliers = 0;
                    seen
                }
            });
            self.seen_at = now;
            self.since_seen_m = 0.;
        }
        if self.stop_m.is_some_and(|d| d < -5.) || self.since_seen_m > LOST_AFTER_M {
            self.stop_m = None;
        }

        let model_light = if probs[0] < 0.5 {
            NONE
        } else {
            let (k, p) = [(RED, probs[1]), (GREEN, probs[2]), (YELLOW, probs[3])]
                .into_iter()
                .fold(
                    (NONE, 0.5_f32),
                    |best, c| if c.1 >= best.1 { c } else { best },
                );
            if p >= 0.5 {
                k
            } else {
                NONE
            }
        };
        if model_light != NONE {
            self.light = model_light;
            self.light_at = now;
        } else if now - self.light_at > LIGHT_HOLD_S {
            self.light = NONE;
        }
        let turn = if now - self.turn_at <= TURN_MAX_AGE_S {
            self.turn
        } else {
            0
        };
        let light = match (turn, self.light) {
            (1, _) => NONE,
            (-1, RED) if probs[4] >= 0.5 => GREEN,
            (_, light) => light,
        };
        Output {
            light,
            model_light,
            probs,
            stop_prob,
            stop_model_m,
            stop_m: self.stop_m,
            stop_age_s: if self.stop_m.is_some() {
                now - self.seen_at
            } else {
                f64::NAN
            },
            crosswalk_prob: sigmoid(aux[8]),
            crosswalk_m: aux[9] * 50.,
            turn,
        }
    }
}

/// CLOCK_BOOTTIME ns, the clock of plannerd's stop-line samples.
pub fn boot_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    u64::try_from(now.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0))
}

/// The `nooAux` event (cereal `Custom.NooAux`).
pub fn message(
    aux: &[f32; NOO_AUX_LEN],
    out: &Output,
    frame_id: u32,
    mono_ns: u64,
    sample_boot_ns: u64,
) -> Result<Vec<u8>, Error> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_valid(true);
    event.set_log_mono_time(mono_ns);
    let mut m = event.init_noo_aux();
    m.set_version(0);
    m.set_frame_id(frame_id);
    let mut raw = m.reborrow().init_raw(NOO_AUX_LEN as u32);
    for (i, &x) in aux.iter().enumerate() {
        raw.set(i as u32, x);
    }
    m.set_sample_boot_time(sample_boot_ns);
    m.set_light(out.light);
    m.set_model_light(out.model_light);
    m.set_light_prob(out.probs[0]);
    m.set_red_prob(out.probs[1]);
    m.set_green_prob(out.probs[2]);
    m.set_yellow_prob(out.probs[3]);
    m.set_left_arrow_prob(out.probs[4]);
    m.set_stop_line_prob(out.stop_prob);
    m.set_stop_line_model(out.stop_model_m);
    m.set_stop_line_distance(out.stop_m.map_or(f32::NAN, |d| d as f32));
    m.set_stop_line_age(out.stop_age_s as f32);
    m.set_crosswalk_prob(out.crosswalk_prob);
    m.set_crosswalk_distance(out.crosswalk_m);
    m.set_turn(out.turn);
    Ok(capnp::serialize::write_message_to_words(&message))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: f32 = 4.;
    const OFF: f32 = -4.;

    fn aux(light: u8, arrow: bool, stop_m: Option<f32>) -> [f32; NOO_AUX_LEN] {
        let mut a = [OFF; NOO_AUX_LEN];
        if light != NONE {
            a[0] = ON;
            a[usize::from(light)] = ON;
        }
        if arrow {
            a[4] = ON;
        }
        a[5] = 0.;
        if let Some(d) = stop_m {
            a[6] = ON;
            a[7] = d / 50.;
        } else {
            a[7] = 0.;
        }
        a[9] = 0.;
        a
    }

    #[test]
    fn red_with_a_stop_line_is_tracked_and_dead_reckoned_under_the_bonnet() {
        let mut f = Filter::default();
        let mut t = 0.;
        let mut out = f.update(&aux(RED, false, Some(40.)), 10., t);
        assert_eq!((out.light, out.stop_m), (RED, Some(40.)));
        // 0.5 m per frame closer, a noisy sighting is pulled in by STOP_GAIN.
        t += 0.05;
        out = f.update(&aux(RED, false, Some(41.5)), 10., t);
        assert!((out.stop_m.unwrap() - (39.5 + 0.3 * 2.)).abs() < 1e-6);
        // The line disappears: dead reckoning only.
        let before = out.stop_m.unwrap();
        for _ in 0..20 {
            t += 0.05;
            out = f.update(&aux(RED, false, None), 10., t);
        }
        assert!((out.stop_m.unwrap() - (before - 10.)).abs() < 1e-6);
        // Stopped for a long red: kept.
        for _ in 0..1200 {
            t += 0.05;
            out = f.update(&aux(RED, false, None), 0., t);
        }
        assert!(out.stop_m.is_some());
        assert_eq!(out.light, RED);
    }

    #[test]
    fn the_stop_line_is_lost_after_driving_without_it() {
        let mut f = Filter::default();
        let mut t = 0.;
        f.update(&aux(NONE, false, Some(70.)), 10., t);
        let mut out = Output::default();
        for _ in 0..81 {
            t += 0.05;
            out = f.update(&aux(NONE, false, None), 10., t);
        }
        assert_eq!(out.stop_m, None);
    }

    #[test]
    fn outliers_need_three_in_a_row_to_restart_the_line() {
        let mut f = Filter::default();
        let mut t = 0.;
        f.update(&aux(NONE, false, Some(30.)), 0., t);
        for k in 0..3 {
            t += 0.05;
            let out = f.update(&aux(NONE, false, Some(60.)), 0., t);
            let want = if k < 2 { 30. } else { 60. };
            assert!(
                (out.stop_m.unwrap() - want).abs() < 1e-3,
                "{k} {:?}",
                out.stop_m
            );
        }
    }

    #[test]
    fn a_dropped_frame_keeps_the_colour_for_half_a_second() {
        let mut f = Filter::default();
        f.update(&aux(RED, false, None), 5., 0.);
        assert_eq!(f.update(&aux(NONE, false, None), 5., 0.3).light, RED);
        assert_eq!(f.update(&aux(NONE, false, None), 5., 0.6).light, NONE);
    }

    #[test]
    fn route_turns_change_the_light() {
        let mut f = Filter::default();
        f.set_turn(-1, 0.);
        assert_eq!(f.update(&aux(RED, true, None), 5., 0.05).light, GREEN);
        assert_eq!(f.update(&aux(RED, false, None), 5., 0.1).light, RED);
        f.set_turn(1, 0.1);
        let out = f.update(&aux(RED, false, None), 5., 0.15);
        assert_eq!((out.light, out.model_light), (NONE, RED));
        // Stale guidance is ignored.
        assert_eq!(f.update(&aux(RED, false, None), 5., 2.2).light, RED);
    }

    #[test]
    fn turn_reads_the_current_guidance_class_and_distance() {
        let at = |turn_type, distance_m| noo::Inputs {
            navi: Some(noo::Navi {
                current: Some(noo::Guidance {
                    turn_type,
                    distance_m,
                }),
                ..Default::default()
            }),
            recog: None,
        };
        assert_eq!(turn(&at(12, 120)), -1);
        assert_eq!(turn(&at(14, 50)), -1);
        assert_eq!(turn(&at(12, 200)), 0);
        assert_eq!(turn(&at(13, 80)), 1);
        assert_eq!(turn(&at(13, 120)), 0);
        assert_eq!(turn(&noo::Inputs::default()), 0);
    }

    #[test]
    fn the_message_carries_the_raw_values_and_a_nan_line() {
        let a = aux(GREEN, false, None);
        let mut f = Filter::default();
        let out = f.update(&a, 3., 1.);
        let bytes = message(&a, &out, 7, 11, 13).unwrap();
        let reader =
            capnp::serialize::read_message(&mut bytes.as_slice(), Default::default()).unwrap();
        let e = reader.get_root::<event::Reader>().unwrap();
        let Ok(event::Which::NooAux(Ok(m))) = e.which() else {
            panic!("not nooAux");
        };
        assert_eq!(
            (m.get_frame_id(), m.get_sample_boot_time(), m.get_light()),
            (7, 13, GREEN)
        );
        assert_eq!(m.get_raw().unwrap().len(), NOO_AUX_LEN as u32);
        assert!(m.get_stop_line_distance().is_nan());
    }
}
