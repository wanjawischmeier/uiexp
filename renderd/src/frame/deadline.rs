//! How long a frame may wait for layout. wgpu gives no deadline, so it is estimated: the
//! monitor's refresh period from the start of the frame, minus the recent cost of drawing and
//! a safety margin of a quarter period. `RENDERD_FRAME_BUDGET_MS` replaces the estimate.

use std::time::Duration;

const DEFAULT_PERIOD: Duration = Duration::from_nanos(16_666_667);

pub struct Deadline {
    period: Duration,
    draw: Duration, // decaying maximum
    fixed: Option<Duration>,
}

impl Deadline {
    pub fn new() -> Deadline {
        let fixed = std::env::var("RENDERD_FRAME_BUDGET_MS")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|ms| (0.0..=100.0).contains(ms))
            .map(|ms| Duration::from_secs_f64(ms / 1000.0));
        Deadline { period: DEFAULT_PERIOD, draw: Duration::ZERO, fixed }
    }

    /// Unknown or absurd rates keep the current period.
    pub fn set_refresh(&mut self, millihertz: Option<u32>) {
        if let Some(mhz) = millihertz.filter(|m| (10_000..=1_000_000).contains(m)) {
            self.period = Duration::from_secs_f64(1000.0 / mhz as f64);
        }
    }

    pub fn period(&self) -> Duration {
        self.period
    }

    /// Time from the end of the wait to the frame being presented.
    pub fn observe_draw(&mut self, took: Duration) {
        // capped, so one stall cannot take away the whole budget
        self.draw = took.max(self.draw - self.draw / 16).min(self.period / 2);
    }

    /// Time from the start of the frame until layout results must be in.
    pub fn budget(&self) -> Duration {
        self.fixed.unwrap_or_else(|| self.period.saturating_sub(self.draw + self.period / 4))
    }

    /// Frames missed, given the time between two frame starts.
    pub fn missed(&self, interval: Duration) -> u64 {
        if interval <= self.period * 3 / 2 {
            return 0;
        }
        (interval.as_secs_f64() / self.period.as_secs_f64()).round() as u64 - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_and_missed_frames_follow_the_refresh_rate() {
        let ms = Duration::from_millis;
        let mut d = Deadline { period: DEFAULT_PERIOD, draw: Duration::ZERO, fixed: None };
        d.set_refresh(Some(100_000));
        d.set_refresh(Some(0));
        assert_eq!((d.period(), d.budget()), (ms(10), Duration::from_micros(7500)));
        d.observe_draw(ms(2));
        assert_eq!(d.budget(), Duration::from_micros(5500));
        d.observe_draw(ms(100));
        assert_eq!(d.budget(), Duration::from_micros(2500));
        assert_eq!((d.missed(ms(10)), d.missed(ms(30))), (0, 2));
    }
}
