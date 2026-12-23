//! The part of the clip that is played and exported. Pure, no UI types.

use super::clip::ClipInfo;

/// How precisely to seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    /// To a nearby keyframe. Fast, for scrubbing.
    Keyframe,
    /// To the exact frame.
    Exact,
}

/// The part of the clip to play and export, in seconds. `end` is exclusive, and
/// there is always at least one frame inside, or the whole clip if that is
/// shorter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selection {
    pub start: f64,
    pub end: f64,
    /// Length of the clip.
    duration: f64,
    /// Length of a frame.
    frame: f64,
    /// When the first and the last frame of the clip are shown.
    first_frame: f64,
    latest: f64,
}

impl Selection {
    /// Selects the whole clip.
    pub fn new(clip: &ClipInfo) -> Self {
        Self {
            start: 0.0,
            end: clip.duration,
            duration: clip.duration,
            frame: 1.0 / clip.fps,
            first_frame: clip.first_frame,
            latest: clip.last_frame,
        }
    }

    pub fn with_start(self, time: f64) -> Self {
        let latest = (self.end - self.frame).min(self.latest).max(0.0);
        Self {
            start: time.clamp(0.0, latest),
            ..self
        }
    }

    pub fn with_end(self, time: f64) -> Self {
        let earliest = (self.start + self.frame).min(self.duration);
        Self {
            end: time.clamp(earliest, self.duration),
            ..self
        }
    }

    /// Starts at `time`. Goes on to the end of the clip if it ended before that.
    pub fn starting_at(self, time: f64) -> Self {
        let is_before = time > self.end - self.tolerance();
        let end = if is_before { self.duration } else { self.end };
        Self { end, ..self }.with_start(time)
    }

    /// Ends at `time`. Starts with the clip if it started after that.
    pub fn ending_at(self, time: f64) -> Self {
        let is_after = time < self.start + self.tolerance();
        let start = if is_after { 0.0 } else { self.start };
        Self { start, ..self }.with_end(time)
    }

    pub fn length(self) -> f64 {
        self.end - self.start
    }

    /// How inexact times from mpv are at most. Not a part of the average frame:
    /// a clip with a variable frame rate can have much shorter ones.
    fn tolerance(self) -> f64 {
        tolerance(self.frame)
    }

    /// Whether the frame shown at this time is selected.
    pub fn contains(self, time: f64) -> bool {
        let tolerance = self.tolerance();
        time >= self.start - tolerance && time < self.end - tolerance
    }

    /// The time of the last selected frame.
    pub fn last_frame(self) -> f64 {
        (self.end - self.frame).max(self.start)
    }

    /// The start of the frame nearest to `time`. The end of the clip counts,
    /// so that the selection can reach it.
    pub fn snap(self, time: f64) -> f64 {
        if self.duration - time < self.frame / 2.0 {
            self.duration
        } else {
            let frames = ((time - self.first_frame) / self.frame).round();
            (self.first_frame + frames * self.frame).max(0.0)
        }
    }
}

/// How far apart two times of the same frame can be, if a frame lasts `frame`
/// seconds.
pub fn tolerance(frame: f64) -> f64 {
    (frame * 0.4).min(0.005)
}

#[cfg(test)]
mod tests {
    use super::super::testing::clip_info;
    use super::*;

    fn whole_clip(duration: f64, first_frame: f64) -> Selection {
        Selection::new(&ClipInfo {
            duration,
            last_frame: duration - 0.04,
            first_frame,
            fps: 25.0,
            ..clip_info(64, 64)
        })
    }

    #[test]
    fn the_selection_holds_at_least_one_frame() {
        let whole = whole_clip(10.0, 0.0);
        assert_eq!((whole.start, whole.end, whole.length()), (0.0, 10.0, 10.0));
        let selection = whole.with_start(2.0).with_end(6.0);
        assert_eq!((selection.start, selection.end), (2.0, 6.0));
        assert_eq!(selection.with_start(8.0).start, 6.0 - 0.04);
        assert_eq!(selection.with_end(1.0).end, 2.0 + 0.04);
        assert_eq!(whole.with_start(-1.0).with_end(99.0), whole);
        // A clip shorter than its frame.
        let still = whole_clip(0.01, 0.0);
        assert_eq!(still.with_start(1.0).with_end(0.0), still);
    }

    #[test]
    fn the_selection_starts_no_later_than_the_last_frame() {
        // The audio goes on for a little longer than the video.
        let clip = Selection {
            latest: 9.96,
            ..whole_clip(10.05, 0.0)
        };
        assert!((clip.with_start(10.05).start - 9.96).abs() < 1e-9);
        assert_eq!(clip.with_start(10.05).end, 10.05);
    }

    #[test]
    fn new_limits_push_the_old_ones_away() {
        let selection = whole_clip(10.0, 0.0).with_start(2.0).with_end(4.0);
        let limits = |selection: Selection| (selection.start, selection.end);
        assert_eq!(limits(selection.starting_at(3.0)), (3.0, 4.0));
        assert_eq!(limits(selection.starting_at(6.0)), (6.0, 10.0));
        assert_eq!(limits(selection.starting_at(4.0)), (4.0, 10.0));
        // The last selected frame, a little late.
        assert_eq!(limits(selection.starting_at(3.9601)), (3.96, 4.0));
        assert_eq!(limits(selection.ending_at(3.0)), (2.0, 3.0));
        assert_eq!(limits(selection.ending_at(1.0)), (0.0, 1.0));
        assert_eq!(limits(selection.ending_at(2.0)), (0.0, 2.0));
        assert_eq!(limits(selection.ending_at(0.0)), (0.0, 0.04));
    }

    #[test]
    fn the_end_of_the_selection_is_exclusive() {
        let selection = whole_clip(10.0, 0.0).with_start(2.0).with_end(6.0);
        assert!(selection.contains(2.0) && selection.contains(5.96));
        assert!(!selection.contains(1.96) && !selection.contains(6.0));
        assert!((selection.last_frame() - 5.96).abs() < 1e-9);
    }

    #[test]
    fn times_snap_to_frames() {
        let clip = whole_clip(10.01, 0.0);
        assert!((clip.snap(2.05) - 2.04).abs() < 1e-9);
        assert!((clip.snap(2.07) - 2.08).abs() < 1e-9);
        assert_eq!(clip.snap(10.0), 10.01);
        // The first frame is shown a little after the audio starts.
        let late = whole_clip(10.01, 0.023);
        assert!((late.snap(2.05) - 2.063).abs() < 1e-9);
        assert_eq!(late.snap(0.0), 0.0);
    }
}
