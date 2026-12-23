//! Parameter smoothing, so that control changes never click.

/// A value that glides toward its target exponentially and then lands on it
/// exactly.
#[derive(Clone, Copy)]
pub struct Smoothed {
    value: f32,
    target: f32,
    coeff: f32,
    time_s: f32,
}

impl Smoothed {
    /// `time_s` is the time constant: about 63 % of a step is covered in that
    /// time, and the value has landed after roughly ten of them.
    pub fn new(value: f32, time_s: f32, sample_rate: u32) -> Self {
        let mut s = Smoothed { value, target: value, coeff: 1.0, time_s };
        s.set_sample_rate(sample_rate);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.coeff = 1.0 - (-1.0 / (self.time_s * sample_rate as f32)).exp();
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// The current value, without advancing.
    pub fn value(&self) -> f32 {
        self.value
    }

    /// Go to `value` at once, without gliding.
    pub fn jump(&mut self, value: f32) {
        self.value = value;
        self.target = value;
    }

    pub fn is_settled(&self) -> bool {
        self.value == self.target
    }

    /// Advance one sample and return the current value.
    #[inline]
    pub fn next(&mut self) -> f32 {
        if self.value != self.target {
            self.value += (self.target - self.value) * self.coeff;
            if (self.target - self.value).abs() < 1e-5 {
                self.value = self.target;
            }
        }
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glides_and_lands_exactly() {
        let mut s = Smoothed::new(0.0, 0.005, 48_000);
        s.set(1.0);
        let first = s.next();
        assert!(first > 0.0 && first < 0.01, "{first}");
        // Monotonic, never overshoots.
        let mut prev = first;
        for _ in 0..48_000 / 10 {
            let v = s.next();
            assert!(v >= prev && v <= 1.0);
            prev = v;
        }
        assert_eq!(prev, 1.0);
        assert!(s.is_settled());
    }

    #[test]
    fn covers_most_of_a_step_within_a_few_time_constants() {
        let mut s = Smoothed::new(1.0, 0.005, 48_000);
        s.set(0.0);
        let mut v = 1.0;
        for _ in 0..(0.005 * 48_000.0 * 3.0) as usize {
            v = s.next();
        }
        assert!(v < 0.06, "{v}");
    }
}
