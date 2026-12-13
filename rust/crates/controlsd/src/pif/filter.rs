//! Small filters the PIF shadow learner needs, written to run inside
//! controlsd's frame loop: fixed arithmetic, no allocation per frame, no panic
//! and no NaN for finite input.

/// controlsd's frame period. The learner counts frames, not wall time, so a
/// jittered loop stretches real time but never its own windows.
pub const DT: f64 = 0.01;

/// First-order low pass, `y += a * (x - y)`.
#[derive(Clone, Copy, Debug)]
pub struct LowPass {
    pub value: f64,
    alpha: f64,
    primed: bool,
}

impl LowPass {
    pub fn new(cutoff_hz: f64) -> Self {
        let alpha = if cutoff_hz > 0. {
            1. - (-2. * std::f64::consts::PI * cutoff_hz * DT).exp()
        } else {
            1.
        };
        Self {
            value: 0.,
            alpha: alpha.clamp(0., 1.),
            primed: false,
        }
    }
    /// The first finite sample becomes the filter's state, so a learner that
    /// starts while the car is already turning does not see a fake transient.
    pub fn update(&mut self, x: f64) -> f64 {
        if x.is_finite() {
            if self.primed {
                self.value += self.alpha * (x - self.value);
            } else {
                self.value = x;
                self.primed = true;
            }
        }
        self.value
    }
    pub fn reset(&mut self) {
        self.value = 0.;
        self.primed = false;
    }
}

/// A fixed-length delay line: `push` returns the value from `frames` frames ago.
#[derive(Clone, Debug)]
pub struct Delay {
    pub frames: usize,
    buf: Vec<f64>,
    next: usize,
}

impl Delay {
    pub fn new(frames: usize) -> Self {
        let frames = frames.min(1000);
        Self {
            frames,
            buf: vec![0.; frames + 1],
            next: 0,
        }
    }
    pub fn push(&mut self, x: f64) -> f64 {
        let value = if x.is_finite() { x } else { 0. };
        self.buf[self.next] = value;
        self.next = (self.next + 1) % self.buf.len();
        self.buf[self.next]
    }
    pub fn reset(&mut self) {
        self.buf.fill(0.);
        self.next = 0;
    }
}

/// Median of a slice (sorts in place). `NaN` is not expected here: callers
/// only collect finite samples.
pub fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        0.5 * (values[middle - 1] + values[middle])
    } else {
        values[middle]
    }
}

/// Running mean square, reset by the caller each window.
#[derive(Clone, Copy, Debug, Default)]
pub struct MeanSquare {
    sum: f64,
    n: u64,
}
impl MeanSquare {
    pub fn push(&mut self, x: f64) {
        if x.is_finite() {
            self.sum += x * x;
            self.n += 1;
        }
    }
    pub fn rms(&self) -> f64 {
        if self.n == 0 {
            0.
        } else {
            (self.sum / self.n as f64).sqrt()
        }
    }
    pub fn reset(&mut self) {
        self.sum = 0.;
        self.n = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_pass_moves_towards_the_input_and_seeds_on_the_first_sample() {
        let mut filter = LowPass::new(1.);
        assert_eq!(filter.update(3.), 3.);
        let next = filter.update(0.);
        assert!(next < 3. && next > 2.7);
        // NaN is ignored, not stored.
        filter.update(f64::NAN);
        assert!(filter.value.is_finite());
    }

    #[test]
    fn delay_returns_the_value_from_the_requested_number_of_frames_ago() {
        let mut delay = Delay::new(3);
        let out: Vec<f64> = (0..6).map(|i| delay.push(i as f64)).collect();
        assert_eq!(out, vec![0., 0., 0., 0., 1., 2.]);
    }

    #[test]
    fn median_handles_odd_and_even_lengths() {
        assert_eq!(median(&mut [3., 1., 2.]), 2.);
        assert_eq!(median(&mut [4., 1., 3., 2.]), 2.5);
        assert!(median(&mut []).is_nan());
    }
}
