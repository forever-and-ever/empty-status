use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Ema {
    tau: Duration,
    value: Option<(f64, Instant)>,
}

impl Ema {
    pub const fn new(tau: Duration) -> Self {
        Self { tau, value: None }
    }

    pub fn reset(&mut self) {
        self.value = None;
    }

    pub fn push(&mut self, sample: f64, at: Instant) -> f64 {
        let value = self.value.map_or(sample, |(previous, previous_at)| {
            let weight = (-at.saturating_duration_since(previous_at).as_secs_f64()
                / self.tau.as_secs_f64())
            .exp();
            previous * weight + sample * (1.0 - weight)
        });
        self.value = Some((value, at));
        value
    }
}

/// Mean rate of a monotonic counter over `elapsed` seconds; a counter reset reads as zero.
pub fn rate(current: u64, previous: u64, elapsed: f64) -> f64 {
    if elapsed > 0.0 {
        current.saturating_sub(previous) as f64 / elapsed
    } else {
        0.0
    }
}
