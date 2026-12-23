//! The overview waveform of a whole track.

use djane_analysis::grid::{BarGrid, TempoMap};
use djane_engine::Track;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};

/// How much of the track the zoomed view shows, in seconds.
const ZOOM_SPAN_S: f64 = 8.0;

/// The zoomed view as drawn: for handling the mouse on it.
pub struct Zoomed {
    pub response: egui::Response,
    /// How much track one point of width stands for, in seconds.
    pub seconds_per_point: f64,
}

/// Where the hand wants the playhead while it drags the zoomed view: the
/// audio that was under the pointer when it came down stays under it.
/// Dragging to the right pulls earlier audio to the playhead.
pub fn dragged_position(
    grabbed_position_s: f64,
    grabbed_x: f32,
    pointer_x: f32,
    seconds_per_point: f64,
    duration_s: f64,
) -> f64 {
    let moved = (pointer_x - grabbed_x) as f64 * seconds_per_point;
    (grabbed_position_s - moved).clamp(0.0, duration_s.max(0.0))
}

/// A track reduced to its lowest and highest sample per slice of time.
pub struct Peaks {
    /// (lowest, highest) per bucket, of the two channels averaged.
    buckets: Vec<(f32, f32)>,
}

impl Peaks {
    pub fn compute(track: &Track, bucket_count: usize) -> Peaks {
        let frames = track.frames();
        let bucket_count = bucket_count.min(frames).max(1);
        let mut buckets = Vec::with_capacity(bucket_count);
        for b in 0..bucket_count {
            let from = b * frames / bucket_count;
            let to = ((b + 1) * frames / bucket_count).max(from + 1).min(frames);
            let (mut low, mut high) = (0.0f32, 0.0f32);
            for frame in track.samples[from * 2..to * 2].chunks_exact(2) {
                let mono = (frame[0] + frame[1]) * 0.5;
                low = low.min(mono);
                high = high.max(mono);
            }
            buckets.push((low, high));
        }
        Peaks { buckets }
    }

    /// Lowest and highest value between two points of the track, each given
    /// as a fraction 0..1 of its length.
    fn range(&self, from: f32, to: f32) -> (f32, f32) {
        let n = self.buckets.len();
        let first = ((from * n as f32) as usize).min(n - 1);
        let last = ((to * n as f32).ceil() as usize).clamp(first + 1, n);
        self.buckets[first..last]
            .iter()
            .fold((0.0f32, 0.0f32), |(lo, hi), &(l, h)| (lo.min(l), hi.max(h)))
    }
}

/// Draw the overview. `progress` is the playhead as a fraction 0..1.
/// Returns the fraction of the track the user clicked or dragged to, if any.
pub fn overview(
    ui: &mut egui::Ui,
    peaks: Option<&Peaks>,
    progress: f32,
    height: f32,
    colour: Color32,
) -> Option<f32> {
    let size = vec2(ui.available_width(), height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);

    let peaks = peaks?;

    let mid = rect.center().y;
    let half = rect.height() * 0.5 - 2.0;
    let columns = rect.width().floor().max(1.0) as usize;
    let played = colour.gamma_multiply(0.45);
    for x in 0..columns {
        let from = x as f32 / columns as f32;
        let to = (x + 1) as f32 / columns as f32;
        let (low, high) = peaks.range(from, to);
        let px = rect.left() + x as f32 + 0.5;
        // At least one pixel tall, so silence still shows as a line.
        let top = mid - (high * half).max(0.5);
        let bottom = mid - (low * half).min(-0.5);
        let stroke = Stroke::new(1.0, if from < progress { played } else { colour });
        painter.line_segment([pos2(px, top), pos2(px, bottom)], stroke);
    }

    let playhead = rect.left() + progress.clamp(0.0, 1.0) * rect.width();
    painter.rect_filled(
        Rect::from_min_max(pos2(playhead - 1.0, rect.top()), pos2(playhead + 1.0, rect.bottom())),
        0.0,
        Color32::WHITE,
    );

    if response.clicked() || response.dragged() {
        let pointer = response.interact_pointer_pos()?;
        return Some(((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
    }
    None
}

/// Draw the stretch of the track around the playhead, with the beat grid
/// over it. The playhead stays in the middle and the track moves past it.
pub fn zoomed(
    ui: &mut egui::Ui,
    peaks: Option<&Peaks>,
    duration_s: f64,
    position_s: f64,
    height: f32,
    colour: Color32,
    grid: Option<(&TempoMap, &BarGrid)>,
) -> Zoomed {
    let size = vec2(ui.available_width(), height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    let per_point = ZOOM_SPAN_S / rect.width().max(1.0) as f64;
    let zoomed = Zoomed { response, seconds_per_point: per_point };
    let Some(peaks) = peaks else {
        return zoomed;
    };
    if duration_s <= 0.0 {
        return zoomed;
    }

    let left_s = position_s - ZOOM_SPAN_S / 2.0;
    let x_of = |time_s: f64| rect.left() + ((time_s - left_s) / per_point) as f32;

    let mid = rect.center().y;
    let half = rect.height() * 0.5 - 2.0;
    let stroke = Stroke::new(1.0, colour);
    for x in 0..rect.width().floor() as usize {
        let from_s = left_s + x as f64 * per_point;
        let to_s = from_s + per_point;
        if to_s < 0.0 || from_s > duration_s {
            continue;
        }
        let (low, high) =
            peaks.range((from_s / duration_s) as f32, (to_s / duration_s) as f32);
        let px = rect.left() + x as f32 + 0.5;
        let top = mid - (high * half).max(0.5);
        let bottom = mid - (low * half).min(-0.5);
        painter.line_segment([pos2(px, top), pos2(px, bottom)], stroke);
    }

    if let Some((tempo, bars)) = grid {
        let first = tempo.beat_position(left_s).map_or(0.0, |p| p.floor().max(0.0)) as usize;
        let one_colour = Color32::WHITE;
        let beat_colour = Color32::from_white_alpha(110);
        for beat in first.. {
            let Some(time_s) = tempo.beat_time(beat) else {
                break;
            };
            if time_s > left_s + ZOOM_SPAN_S {
                break;
            }
            let x = x_of(time_s);
            let in_bar = bars.beat_in_bar(tempo, beat);
            let (line, text) = if in_bar == 0 {
                (Stroke::new(2.0, one_colour), one_colour)
            } else {
                (Stroke::new(1.0, beat_colour), beat_colour)
            };
            painter.vline(x, rect.y_range(), line);
            painter.text(
                pos2(x + 3.0, rect.top() + 1.0),
                Align2::LEFT_TOP,
                in_bar + 1,
                FontId::proportional(10.0),
                text,
            );
        }
    }

    // The playhead, fixed in the middle.
    let centre = rect.center().x;
    painter.rect_filled(
        Rect::from_min_max(pos2(centre - 1.0, rect.top()), pos2(centre + 1.0, rect.bottom())),
        0.0,
        Color32::from_rgb(255, 80, 80),
    );
    zoomed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(samples: Vec<f32>) -> Track {
        Track { sample_rate: 44_100, samples }
    }

    #[test]
    fn buckets_hold_the_extremes_of_their_slice() {
        // Four frames, mono-compatible: 0.5, −0.5, 0.25, 0.0
        let t = track(vec![0.5, 0.5, -0.5, -0.5, 0.25, 0.25, 0.0, 0.0]);
        let peaks = Peaks::compute(&t, 2);
        assert_eq!(peaks.buckets, vec![(-0.5, 0.5), (0.0, 0.25)]);
    }

    #[test]
    fn dragging_keeps_the_audio_under_the_pointer() {
        // 100 points to the second: dragging 50 points to the right brings
        // audio half a second earlier to the playhead.
        assert_eq!(dragged_position(30.0, 400.0, 450.0, 0.01, 200.0), 29.5);
        assert_eq!(dragged_position(30.0, 400.0, 300.0, 0.01, 200.0), 31.0);
        assert_eq!(dragged_position(30.0, 400.0, 400.0, 0.01, 200.0), 30.0);
        // Not past the ends of the track.
        assert_eq!(dragged_position(0.2, 400.0, 900.0, 0.01, 200.0), 0.0);
        assert_eq!(dragged_position(199.9, 400.0, 0.0, 0.01, 200.0), 200.0);
    }

    #[test]
    fn channels_are_averaged() {
        let t = track(vec![1.0, 0.0, -1.0, 0.0]);
        let peaks = Peaks::compute(&t, 1);
        assert_eq!(peaks.buckets, vec![(-0.5, 0.5)]);
    }

    #[test]
    fn short_and_empty_tracks_do_not_panic() {
        assert_eq!(Peaks::compute(&track(vec![]), 100).buckets.len(), 1);
        assert_eq!(Peaks::compute(&track(vec![0.1, 0.1]), 100).buckets, vec![(0.0, 0.1)]);
    }

    #[test]
    fn range_covers_the_requested_span() {
        let t = track((0..8).flat_map(|i| [i as f32 / 10.0; 2]).collect());
        let peaks = Peaks::compute(&t, 8);
        assert_eq!(peaks.range(0.0, 1.0), (0.0, 0.7));
        assert_eq!(peaks.range(0.5, 0.75), (0.0, 0.5));
        // Past the end stays inside the data.
        assert_eq!(peaks.range(1.0, 1.0), (0.0, 0.7));
    }
}
