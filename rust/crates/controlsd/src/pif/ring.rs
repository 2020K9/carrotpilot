//! The 3 s frame ring and the window peaks a steering error event reports.
//!
//! Spec: handoff-tmp/k9-pif-adaptive-learning-spec.md §9.2. Every peak keeps
//! its own time: the strongest torque, the strongest steer rate and the
//! strongest lateral acceleration do not have to happen on the same frame, and
//! a diagnosis that assumes they do is wrong.

use super::filter::DT;

/// 3.0 s at 100 Hz.
pub const RING: usize = 300;
/// 1.0 s at 100 Hz (the W1 window).
pub const W1: usize = 100;

/// One frame as the learner sees it. f32 keeps the ring at ~15 KB.
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    pub u_req: f32,
    pub u_can: f32,
    pub can_raw: f32,
    pub angle: f32,
    pub rate: f32,
    pub a_yaw: f32,
    pub a_vm: f32,
    pub curvature: f32,
    pub a_des: f32,
    pub t_col: f32,
    pub t_eps: f32,
    pub speed: f32,
    pub error: f32,
    pub p: f32,
    pub i: f32,
    pub f: f32,
    pub flags: u32,
    pub pressed: bool,
    pub blinker: bool,
    pub active: bool,
    pub saturated: bool,
}

impl Frame {
    /// Every signal a diagnosis reads. A frame with a missing one is kept as
    /// recorded (a zero would read as a real measurement) and skipped where it
    /// would be used.
    pub fn is_finite(&self) -> bool {
        [
            self.u_req,
            self.u_can,
            self.angle,
            self.rate,
            self.a_yaw,
            self.a_vm,
            self.curvature,
            self.a_des,
            self.t_col,
            self.speed,
            self.error,
        ]
        .iter()
        .all(|value| value.is_finite())
    }
}

/// Fixed ring ordered oldest -> newest on read; `back` indexes from the newest
/// frame (0 = this frame).
#[derive(Clone)]
pub struct Ring {
    frames: [Frame; RING],
    next: usize,
    filled: usize,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            frames: [Frame::default(); RING],
            next: 0,
            filled: 0,
        }
    }
}

impl Ring {
    pub fn push(&mut self, frame: Frame) {
        self.frames[self.next] = frame;
        self.next = (self.next + 1) % RING;
        self.filled = (self.filled + 1).min(RING);
    }
    pub fn len(&self) -> usize {
        self.filled
    }
    pub fn is_empty(&self) -> bool {
        self.filled == 0
    }
    /// `back` = 0 is the newest frame; anything past the filled part is `None`.
    pub fn get(&self, back: usize) -> Option<Frame> {
        if back >= self.filled {
            return None;
        }
        let index = (self.next + RING - 1 - back % RING) % RING;
        Some(self.frames[index])
    }
    pub fn reset(&mut self) {
        self.frames = [Frame::default(); RING];
        self.next = 0;
        self.filled = 0;
    }
}

/// Signed extremes of one signal over a window, each with its own time
/// relative to the trigger (negative = before it).
#[derive(Clone, Copy, Debug)]
pub struct Extreme {
    pub max: f32,
    pub min: f32,
    pub abs: f32,
    pub t_max: f32,
    pub t_min: f32,
    pub t_abs: f32,
    pub seen: bool,
}

impl Default for Extreme {
    fn default() -> Self {
        Self {
            max: 0.,
            min: 0.,
            abs: 0.,
            t_max: 0.,
            t_min: 0.,
            t_abs: 0.,
            seen: false,
        }
    }
}

impl Extreme {
    fn push(&mut self, value: f32, t: f32) {
        if !value.is_finite() {
            return;
        }
        if !self.seen {
            self.seen = true;
            self.max = value;
            self.min = value;
            self.abs = value.abs();
            self.t_max = t;
            self.t_min = t;
            self.t_abs = t;
            return;
        }
        if value > self.max {
            self.max = value;
            self.t_max = t;
        }
        if value < self.min {
            self.min = value;
            self.t_min = t;
        }
        if value.abs() > self.abs {
            self.abs = value.abs();
            self.t_abs = t;
        }
    }
}

/// The window summary a `LateralEvent` carries.
#[derive(Clone, Copy, Debug)]
pub struct Peaks {
    pub frames: usize,
    pub u_req: Extreme,
    pub u_can: Extreme,
    pub can_rate: Extreme,
    pub angle: Extreme,
    pub rate: Extreme,
    pub a_yaw: Extreme,
    pub a_vm: Extreme,
    pub curvature: Extreme,
    pub t_col: Extreme,
    pub t_eps: Extreme,
    pub speed: Extreme,
    pub error: Extreme,
    pub sat_fraction: f32,
    pub pressed_fraction: f32,
    pub blinker: bool,
}

impl Default for Peaks {
    fn default() -> Self {
        Self {
            frames: 0,
            u_req: Extreme::default(),
            u_can: Extreme::default(),
            can_rate: Extreme::default(),
            angle: Extreme::default(),
            rate: Extreme::default(),
            a_yaw: Extreme::default(),
            a_vm: Extreme::default(),
            curvature: Extreme::default(),
            t_col: Extreme::default(),
            t_eps: Extreme::default(),
            speed: Extreme::default(),
            error: Extreme::default(),
            sat_fraction: 0.,
            pressed_fraction: 0.,
            blinker: false,
        }
    }
}

/// Walk the newest `window` frames (capped by what is buffered).
pub fn capture(ring: &Ring, window: usize) -> Peaks {
    let window = window.min(ring.len());
    let mut peaks = Peaks::default();
    if window == 0 {
        return peaks;
    }
    let mut saturated = 0;
    let mut pressed = 0;
    let mut previous_can: Option<f32> = None;
    // Oldest -> newest so the finite difference runs forwards in time.
    for back in (0..window).rev() {
        let Some(frame) = ring.get(back) else {
            break;
        };
        let t = -(back as f32) * DT as f32;
        peaks.frames += 1;
        peaks.u_req.push(frame.u_req, t);
        peaks.u_can.push(frame.u_can, t);
        peaks.angle.push(frame.angle, t);
        peaks.rate.push(frame.rate, t);
        peaks.a_yaw.push(frame.a_yaw, t);
        peaks.a_vm.push(frame.a_vm, t);
        peaks.curvature.push(frame.curvature, t);
        peaks.t_col.push(frame.t_col, t);
        peaks.t_eps.push(frame.t_eps, t);
        peaks.speed.push(frame.speed, t);
        peaks.error.push(frame.error, t);
        if let Some(previous) = previous_can {
            if frame.u_can.is_finite() && previous.is_finite() {
                let rate = (frame.u_can - previous) / DT as f32;
                peaks.can_rate.push(rate, t);
            }
            previous_can = Some(frame.u_can);
        } else {
            previous_can = Some(frame.u_can);
        }
        if frame.saturated {
            saturated += 1;
        }
        if frame.pressed {
            pressed += 1;
        }
        peaks.blinker |= frame.blinker;
    }
    peaks.sat_fraction = saturated as f32 / peaks.frames as f32;
    peaks.pressed_fraction = pressed as f32 / peaks.frames as f32;
    peaks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(u_req: f32, error: f32, saturated: bool) -> Frame {
        Frame {
            u_req,
            error,
            saturated,
            ..Frame::default()
        }
    }

    #[test]
    fn ring_keeps_the_newest_frames_and_indexes_back_from_now() {
        let mut ring = Ring::default();
        for i in 0..(RING + 50) {
            ring.push(frame(i as f32, 0., false));
        }
        assert_eq!(ring.len(), RING);
        assert_eq!(ring.get(0).unwrap().u_req, (RING + 49) as f32);
        assert_eq!(ring.get(RING).map(|f| f.u_req), None);
        assert_eq!(ring.get(RING - 1).unwrap().u_req, 50.0);
    }

    #[test]
    fn a_missing_signal_is_kept_but_never_becomes_a_peak() {
        let mut ring = Ring::default();
        ring.push(frame(0.4, 0.1, false));
        ring.push(frame(f32::NAN, f32::INFINITY, false));
        // Stored as recorded, so a reader can tell it was missing...
        assert!(ring.get(0).unwrap().u_req.is_nan());
        assert!(!ring.get(0).unwrap().is_finite());
        // ...and skipped by the peak search instead of reading as 0.
        let peaks = capture(&ring, RING);
        assert_eq!(peaks.frames, 2);
        assert!((peaks.u_req.min - 0.4).abs() < 1e-6);
        assert!(peaks.error.max.is_finite());
        assert!(peaks.can_rate.seen);
    }

    #[test]
    fn capture_keeps_a_time_for_each_peak() {
        let mut ring = Ring::default();
        // Newest 300 frames: torque peaks 200 frames ago, steer rate 50 ago,
        // lateral acceleration 10 ago. Each must carry its own time.
        for back in (0..300).rev() {
            let u_req = if back == 200 { 0.6 } else { 0.1 };
            let rate = if back == 50 { 250. } else { 5. };
            let a_yaw = if back == 10 { -3.2 } else { 0.2 };
            ring.push(Frame {
                u_req,
                rate,
                a_yaw,
                saturated: back < 30,
                ..Frame::default()
            });
        }
        let peaks = capture(&ring, 300);
        assert_eq!(peaks.frames, 300);
        assert_eq!(peaks.u_req.max, 0.6);
        assert!((peaks.u_req.t_max + 2.0).abs() < 1e-4);
        assert!((peaks.rate.t_abs + 0.5).abs() < 1e-4);
        assert!((peaks.a_yaw.t_abs + 0.1).abs() < 1e-4);
        assert!((peaks.a_yaw.min + 3.2).abs() < 1e-5);
        assert!((peaks.sat_fraction - 0.1).abs() < 1e-5);
    }

    #[test]
    fn the_ring_stays_small_enough_for_the_device() {
        // The design budget is ~17 KB for 300 frames; the f32 layout must stay
        // near it (the learner runs beside controlsd on the comma).
        let size = std::mem::size_of::<Frame>();
        assert!(size <= 80, "frame = {size} bytes");
        assert!(size * RING <= 24 * 1024, "ring = {} bytes", size * RING);
    }

    #[test]
    fn capture_of_an_empty_or_partial_ring_is_safe() {
        let mut ring = Ring::default();
        let empty = capture(&ring, 300);
        assert_eq!(empty.frames, 0);
        ring.push(frame(0.2, 0.1, false));
        let one = capture(&ring, W1);
        assert_eq!(one.frames, 1);
        assert!(one.u_req.seen);
        assert!(!one.can_rate.seen);
    }
}
