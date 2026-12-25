//! The status bar text of a running file operation: counts, speed and time
//! left.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ferrite_core::copy::Progress;
use ferrite_core::format::format_size;

/// Speed is averaged over this long.
const WINDOW: Duration = Duration::from_secs(4);
const SAMPLE_EVERY: Duration = Duration::from_millis(200);

/// Measures how fast a job copies.
#[derive(Default)]
pub struct Meter {
    samples: VecDeque<(Instant, u64)>,
}

impl Meter {
    /// Call often with the bytes copied so far.
    pub fn sample(&mut self, now: Instant, progress: &Progress) {
        if progress.paused {
            self.samples.clear(); // time spent paused is not slowness
            return;
        }
        let due = |(at, _): &(Instant, u64)| now.duration_since(*at) >= SAMPLE_EVERY;
        if self.samples.back().is_none_or(due) {
            self.samples.push_back((now, progress.bytes));
        }
        while self.samples.len() > 2
            && self
                .samples
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) > WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Bytes per second, once there is enough to tell.
    pub fn speed(&self) -> Option<u64> {
        let (first, last) = (self.samples.front()?, self.samples.back()?);
        let seconds = last.0.duration_since(first.0).as_secs_f64();
        (seconds >= 0.5).then(|| (last.1.saturating_sub(first.1) as f64 / seconds) as u64)
    }
}

pub fn text(p: &Progress, speed: Option<u64>) -> String {
    let mut parts = Vec::new();
    if p.total_files > 0 {
        let pct = if p.total_bytes > 0 {
            p.bytes.min(p.total_bytes) as u128 * 100 / u128::from(p.total_bytes)
        } else {
            u128::from(p.files) * 100 / u128::from(p.total_files)
        };
        parts.push(format!(
            "{} of {} files",
            thousands(p.files),
            thousands(p.total_files)
        ));
        parts.push(format!(
            "{} of {} ({pct}%)",
            format_size(p.bytes),
            format_size(p.total_bytes)
        ));
        if let Some(speed) = speed.filter(|s| *s > 0 && !p.paused) {
            let left = p.total_bytes.saturating_sub(p.bytes) / speed;
            parts.push(format!("{}/s", format_size(speed)));
            parts.push(format!("{} left", duration(left)));
        }
    } else if p.total_steps > 1 {
        let pct = p.steps * 100 / p.total_steps;
        parts.push(format!("{} of {} steps ({pct}%)", p.steps, p.total_steps));
    }
    let verb = if p.paused { "Paused" } else { "Working…" };
    if parts.is_empty() {
        return verb.to_owned();
    }
    format!("{verb}   ·   {}", parts.join("   ·   "))
}

fn thousands(n: u64) -> String {
    ferrite_core::format::group_thousands(usize::try_from(n).unwrap_or(usize::MAX))
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{} s", seconds.max(1)),
        60..3600 => format!("{} min", seconds.div_ceil(60)),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn describes_copies_and_other_steps() {
        let mut p = Progress {
            files: 1240,
            total_files: 10_000,
            bytes: 100 * MB,
            total_bytes: 400 * MB,
            ..Progress::default()
        };
        let running = text(&p, Some(10 * MB));
        assert!(running.contains("1,240 of 10,000 files"), "{running}");
        assert!(
            running.contains("(25%)") && running.contains("30 s left"),
            "{running}"
        );
        p.paused = true;
        let paused = text(&p, Some(10 * MB));
        assert!(paused.starts_with("Paused") && !paused.contains("left"));
        let steps = Progress {
            steps: 1,
            total_steps: 4,
            ..Progress::default()
        };
        assert_eq!(text(&steps, None), "Working…   ·   1 of 4 steps (25%)");
        assert_eq!(text(&Progress::default(), None), "Working…");
        assert_eq!(duration(3900), "1 h 5 min");
    }

    #[test]
    fn speed_is_a_recent_average_that_ignores_pauses() {
        let start = Instant::now();
        let mut meter = Meter::default();
        let mut p = Progress::default();
        for i in 0..50u64 {
            p.bytes = if i < 25 { 0 } else { (i - 24) * MB };
            meter.sample(start + Duration::from_millis(i * 200), &p);
        }
        let speed = meter.speed().unwrap();
        assert!((4 * MB..=6 * MB).contains(&speed), "{speed}");
        p.paused = true;
        meter.sample(start + Duration::from_secs(20), &p);
        assert_eq!(meter.speed(), None);
    }
}
