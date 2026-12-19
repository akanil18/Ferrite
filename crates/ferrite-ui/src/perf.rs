//! Frame-time monitor: how long the app's own work takes each frame (input,
//! layout, painting commands), against the 16 ms budget. `F12` shows it;
//! debug builds also log slow frames.
//!
//! puffin's egui viewer needs an older egui, so this small built-in monitor
//! does the job of a profiler overlay.

use std::collections::VecDeque;
use std::time::Duration;

use egui::{Context, Rect, pos2, vec2};

use crate::theme;

/// Frames kept for the averages.
const WINDOW: usize = 240;
/// One frame at 60 Hz.
pub const BUDGET: Duration = Duration::from_millis(16);

#[derive(Default)]
pub struct FrameStats {
    times: VecDeque<Duration>,
    /// Frames over budget since start.
    pub slow: usize,
    pub show: bool,
}

/// A summary of the recent window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub avg: Duration,
    pub p95: Duration,
    pub max: Duration,
}

impl FrameStats {
    pub fn record(&mut self, time: Duration) {
        if self.times.len() == WINDOW {
            self.times.pop_front();
        }
        self.times.push_back(time);
        if time > BUDGET {
            self.slow += 1;
            if cfg!(debug_assertions) {
                eprintln!("ferrite: slow frame: {:.1} ms", time.as_secs_f64() * 1000.0);
            }
        }
    }

    pub fn summary(&self) -> Option<Summary> {
        if self.times.is_empty() {
            return None;
        }
        let mut sorted: Vec<Duration> = self.times.iter().copied().collect();
        sorted.sort();
        let total: Duration = sorted.iter().sum();
        let p95 = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
        Some(Summary {
            avg: total / sorted.len() as u32,
            p95,
            max: *sorted.last().unwrap_or(&Duration::ZERO),
        })
    }

    /// A small readout in the top-right corner of `area`.
    pub fn overlay(&self, ctx: &Context, area: Rect) {
        let Some(s) = self.summary().filter(|_| self.show) else {
            return;
        };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let text = format!(
            "frame {:.2} ms avg · {:.2} p95 · {:.2} max · {} slow",
            ms(s.avg),
            ms(s.p95),
            ms(s.max),
            self.slow
        );
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("ferrite_frame_stats"),
        ));
        let font = theme::mono_font(theme::BADGE_FONT_SIZE + 0.5);
        let galley = painter.layout_no_wrap(text, font, theme::text());
        let size = galley.size() + vec2(20.0, 12.0);
        let rect = Rect::from_min_size(pos2(area.right() - size.x - 12.0, area.top() + 12.0), size);
        painter.rect_filled(
            rect,
            theme::CHIP_RADIUS,
            theme::with_opacity(theme::popup(), 0.94),
        );
        let color = if s.max > BUDGET {
            theme::peach()
        } else {
            theme::success()
        };
        painter.circle_filled(pos2(rect.left() - 8.0, rect.center().y), 3.5, color);
        painter.galley(rect.center() - galley.size() / 2.0, galley, theme::text());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_tracks_a_window() {
        let mut stats = FrameStats::default();
        assert!(stats.summary().is_none());
        for i in 1..=300u64 {
            stats.record(Duration::from_millis(i % 10));
        }
        stats.record(Duration::from_millis(20));
        let s = stats.summary().unwrap();
        assert_eq!(s.max, Duration::from_millis(20));
        assert!(s.avg < Duration::from_millis(6));
        assert_eq!(stats.slow, 1);
        assert_eq!(stats.times.len(), WINDOW);
    }
}
