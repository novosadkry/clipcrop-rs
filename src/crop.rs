//! Crop rectangle maths. Pure: no UI types.
//!
//! Coordinates are display pixels, after rotation and pixel aspect ratio.

/// The shortest side a crop can have.
pub const MIN_SIDE: u32 = 16;

/// A crop as it is exported: even, inside the frame and at least
/// [`MIN_SIDE`] on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// A shape the crop keeps while it is resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aspect {
    Free,
    Source,
    Ratio(u32, u32),
}

impl Aspect {
    pub const ALL: [Self; 6] = [
        Self::Free,
        Self::Source,
        Self::Ratio(16, 9),
        Self::Ratio(9, 16),
        Self::Ratio(1, 1),
        Self::Ratio(4, 5),
    ];

    pub fn label(self) -> String {
        match self {
            Self::Free => "Free".to_owned(),
            Self::Source => "Source".to_owned(),
            Self::Ratio(w, h) => format!("{w}:{h}"),
        }
    }
}

/// One of the eight resize handles. Each side is -1 for left or top, 1 for
/// right or bottom and 0 for the middle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handle {
    pub x: i8,
    pub y: i8,
}

impl Handle {
    /// Corners first, so that they win where handles overlap.
    pub const ALL: [Self; 8] = [
        Self { x: -1, y: -1 },
        Self { x: 1, y: -1 },
        Self { x: -1, y: 1 },
        Self { x: 1, y: 1 },
        Self { x: 0, y: -1 },
        Self { x: 0, y: 1 },
        Self { x: -1, y: 0 },
        Self { x: 1, y: 0 },
    ];
}

/// A rectangle with fractions of a pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl From<Crop> for Area {
    fn from(crop: Crop) -> Self {
        Self {
            x: crop.x.into(),
            y: crop.y.into(),
            w: crop.w.into(),
            h: crop.h.into(),
        }
    }
}

/// Edits the crop. Each edit returns a new value, so a drag can always start
/// from the state it began with.
///
/// The rectangle is kept unrounded. Otherwise the rounding errors of many
/// small zoom steps would add up and change its shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cropper {
    /// Size of the frame, rounded down to even.
    frame: (u32, u32),
    aspect: Aspect,
    area: Area,
}

impl Cropper {
    /// Starts with the full frame, which must be at least [`MIN_SIDE`] on each
    /// side.
    pub fn new(width: u32, height: u32) -> Self {
        let frame = (width & !1, height & !1);
        Self {
            frame,
            aspect: Aspect::Free,
            area: Area {
                x: 0.0,
                y: 0.0,
                w: frame.0.into(),
                h: frame.1.into(),
            },
        }
    }

    /// Back to the full frame. This also unlocks a shape the frame lacks.
    pub fn reset(self) -> Self {
        let aspect = match self.aspect {
            Aspect::Source => Aspect::Source,
            _ => Aspect::Free,
        };
        Self {
            aspect,
            ..Self::new(self.frame.0, self.frame.1)
        }
    }

    pub fn aspect(self) -> Aspect {
        self.aspect
    }

    /// The crop to show and export.
    pub fn crop(self) -> Crop {
        let (frame_w, frame_h) = self.frame;
        let (w, h) = match self.ratio(self.aspect) {
            None => (
                nearest_even(self.area.w).clamp(MIN_SIDE, frame_w),
                nearest_even(self.area.h).clamp(MIN_SIDE, frame_h),
            ),
            // Derive the long side from the rounded short one, so that the
            // shape is off by no more than 1 px.
            Some(ratio) if ratio >= 1.0 => {
                let (h, w) = round_locked(self.area.h, ratio, frame_h, frame_w);
                (w, h)
            }
            Some(ratio) => round_locked(self.area.w, 1.0 / ratio, frame_w, frame_h),
        };
        Crop {
            x: nearest_even(self.area.x).min(frame_w - w),
            y: nearest_even(self.area.y).min(frame_h - h),
            w,
            h,
        }
    }

    /// Whether the frame has room for the smallest crop of this shape.
    pub fn allows(self, aspect: Aspect) -> bool {
        self.ratio(aspect).is_none_or(|ratio| {
            let (w, h) = smallest(ratio);
            w <= f64::from(self.frame.0) && h <= f64::from(self.frame.1)
        })
    }

    /// Locks a shape. The crop keeps its centre and its zoom: a crop that is as
    /// large as its shape allows stays that way.
    pub fn with_aspect(self, aspect: Aspect) -> Self {
        if !self.allows(aspect) {
            return self;
        }
        let Some(ratio) = self.ratio(aspect) else {
            return Self { aspect, ..self };
        };
        let old = self.area;
        let zoom = old.w / self.largest(old.w / old.h).0;
        let w = (self.largest(ratio).0 * zoom).max(smallest(ratio).0);
        let h = w / ratio;
        Self {
            aspect,
            ..self.placed(old.x + (old.w - w) / 2.0, old.y + (old.h - h) / 2.0, w, h)
        }
    }

    /// Moves the crop, stopping at the edges of the frame.
    pub fn moved(self, dx: f64, dy: f64) -> Self {
        let Area { x, y, w, h } = self.area;
        self.placed(x + dx, y + dy, w, h)
    }

    /// Drags a handle. The opposite side stays where it is.
    pub fn resized(self, handle: Handle, dx: f64, dy: f64) -> Self {
        let Area { x, y, w, h } = self.area;
        let shown = self.crop();
        let min = f64::from(MIN_SIDE);
        // How far each side can grow in the direction of the handle.
        let room = |side: i8, start: u32, size: u32, frame: u32| match side {
            1 => frame - start,
            -1 => start + size,
            _ => frame,
        };
        let most_w = room(handle.x, shown.x, shown.w, self.frame.0);
        let most_h = room(handle.y, shown.y, shown.h, self.frame.1);
        let (max_w, max_h) = (f64::from(most_w), f64::from(most_h));
        let wanted_w = w + f64::from(handle.x) * dx;
        let wanted_h = h + f64::from(handle.y) * dy;

        let (new_w, new_h) = match self.ratio(self.aspect) {
            None => (wanted_w.min(max_w).max(min), wanted_h.min(max_h).max(min)),
            Some(ratio) => {
                let wanted = match (handle.x, handle.y) {
                    (_, 0) => wanted_w,
                    (0, _) => wanted_h * ratio,
                    // Follow the pointer in the direction it moved further.
                    _ => wanted_w.max(wanted_h * ratio),
                };
                let new_w = wanted.min(max_w).min(max_h * ratio).max(smallest(ratio).0);
                (new_w, new_w / ratio)
            }
        };
        let sized = |w: f64, h: f64| Self {
            area: Area { w, h, ..self.area },
            ..self
        };
        let mut resized = sized(new_w, new_h);
        let mut size = resized.crop();
        // Rounding can make the long side of a locked shape too long. Then take the
        // next smaller size.
        while (size.w > most_w || size.h > most_h) && size.w.min(size.h) > MIN_SIDE {
            let scale = 1.0 - 2.0 / f64::from(size.w.min(size.h));
            resized = sized(resized.area.w * scale, resized.area.h * scale);
            size = resized.crop();
        }
        if (size.w, size.h) == (shown.w, shown.h) {
            return self;
        }
        // Position and size are rounded one by one, which would make the opposite
        // side jump. So start from where that side is shown.
        let place = |side: i8, start: u32, length: u32, size: u32, centred: f64| match side {
            1 => start.into(),
            -1 => (start + length).saturating_sub(size).into(),
            _ => centred,
        };
        let (new_w, new_h) = (resized.area.w, resized.area.h);
        let centred = self.placed(x + (w - new_w) / 2.0, y + (h - new_h) / 2.0, new_w, new_h);
        Self {
            area: Area {
                x: place(handle.x, shown.x, shown.w, size.w, centred.area.x),
                y: place(handle.y, shown.y, shown.h, size.h, centred.area.y),
                ..centred.area
            },
            ..self
        }
    }

    /// Scales the crop and keeps the point `(px, py)` at the same place inside
    /// it. A factor below 1 makes the crop smaller, which zooms in. The shape
    /// stays the same even when it is not locked.
    pub fn zoomed(self, px: f64, py: f64, factor: f64) -> Self {
        let Area { x, y, w, h } = self.area;
        let min = f64::from(MIN_SIDE);
        let factor = factor
            .min(f64::from(self.frame.0) / w)
            .min(f64::from(self.frame.1) / h)
            .max(min / w)
            .max(min / h);
        self.placed(
            px - (px - x) * factor,
            py - (py - y) * factor,
            w * factor,
            h * factor,
        )
    }

    /// Width divided by height, unless the shape is free.
    fn ratio(self, aspect: Aspect) -> Option<f64> {
        match aspect {
            Aspect::Free => None,
            Aspect::Source => Some(f64::from(self.frame.0) / f64::from(self.frame.1)),
            Aspect::Ratio(w, h) => Some(f64::from(w) / f64::from(h)),
        }
    }

    /// The largest size of a shape that fits the frame.
    fn largest(self, ratio: f64) -> (f64, f64) {
        let w = f64::from(self.frame.0).min(f64::from(self.frame.1) * ratio);
        (w, w / ratio)
    }

    /// Places a rectangle of a valid size as close to `(x, y)` as the frame
    /// allows.
    fn placed(self, x: f64, y: f64, w: f64, h: f64) -> Self {
        let fit = |start: f64, size: f64, frame: u32| start.min(f64::from(frame) - size).max(0.0);
        Self {
            area: Area {
                x: fit(x, w, self.frame.0),
                y: fit(y, h, self.frame.1),
                w,
                h,
            },
            ..self
        }
    }
}

/// The size of the export when the resolution is Auto: the source's size if the
/// crop has the source's shape, which makes it a zoom, otherwise the crop's.
pub fn auto_size(crop: Crop, width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width & !1, height & !1);
    let ratio = f64::from(width) / f64::from(height);
    let (w, h) = (f64::from(crop.w), f64::from(crop.h));
    // Even rounding may move the ratio by up to 2 px.
    let is_zoom = (w - h * ratio).abs().min((h - w / ratio).abs()) < 2.0;
    if is_zoom {
        (width, height)
    } else {
        (crop.w, crop.h)
    }
}

/// Where a part of the video appears on the screen: centred, and as large as
/// fits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// The visible part of the video.
    content: Area,
    /// Where it is on the screen.
    pub screen: Area,
    /// Screen units per video pixel.
    pub scale: f64,
}

impl View {
    pub fn fit(content: Area, screen: Area) -> Self {
        let scale = (screen.w / content.w).min(screen.h / content.h).max(1e-6);
        let (w, h) = (content.w * scale, content.h * scale);
        Self {
            content,
            screen: Area {
                x: screen.x + (screen.w - w) / 2.0,
                y: screen.y + (screen.h - h) / 2.0,
                w,
                h,
            },
            scale,
        }
    }

    pub fn to_screen(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.screen.x + (x - self.content.x) * self.scale,
            self.screen.y + (y - self.content.y) * self.scale,
        )
    }

    pub fn to_video(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.content.x + (x - self.screen.x) / self.scale,
            self.content.y + (y - self.screen.y) / self.scale,
        )
    }
}

fn nearest_even(value: f64) -> u32 {
    (value / 2.0).round().max(0.0) as u32 * 2
}

/// The smallest size of a shape.
fn smallest(ratio: f64) -> (f64, f64) {
    let min = f64::from(MIN_SIDE);
    (min.max(min * ratio), min.max(min / ratio))
}

/// Rounds the short side to even and derives the long one, which is `ratio`
/// times as long. Returns `(short, long)`.
fn round_locked(short: f64, ratio: f64, max_short: u32, max_long: u32) -> (u32, u32) {
    let mut short = nearest_even(short).clamp(MIN_SIDE, max_short);
    let long = |short: u32| nearest_even(f64::from(short) * ratio);
    while long(short) > max_long && short > MIN_SIDE {
        short -= 2;
    }
    (short, long(short).clamp(MIN_SIDE, max_long))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crop(x: u32, y: u32, w: u32, h: u32) -> Crop {
        Crop { x, y, w, h }
    }

    /// Checks what must hold after every edit.
    fn check(cropper: Cropper) {
        let Crop { x, y, w, h } = cropper.crop();
        let (frame_w, frame_h) = cropper.frame;
        assert!([x, y, w, h].iter().all(|side| side % 2 == 0), "{cropper:?}");
        assert!(w >= MIN_SIDE && h >= MIN_SIDE, "{cropper:?}");
        assert!(x + w <= frame_w && y + h <= frame_h, "{cropper:?}");
        if let Some(ratio) = cropper.ratio(cropper.aspect) {
            let (w, h) = (f64::from(w), f64::from(h));
            let error = (w - h * ratio).abs().min((h - w / ratio).abs());
            assert!(error <= 2.0, "off by {error}: {cropper:?}");
        }
    }

    #[test]
    fn starts_with_the_full_frame() {
        assert_eq!(Cropper::new(1920, 1080).crop(), crop(0, 0, 1920, 1080));
        // An odd frame loses its last row and column.
        assert_eq!(Cropper::new(853, 481).crop(), crop(0, 0, 852, 480));
    }

    #[test]
    fn moves_stop_at_the_edges() {
        let small = Cropper::new(1920, 1080).zoomed(960.0, 540.0, 0.5);
        assert_eq!(small.crop(), crop(480, 270, 960, 540));
        assert_eq!(small.moved(1e6, 1e6).crop(), crop(960, 540, 960, 540));
        assert_eq!(small.moved(-1e6, -1e6).crop(), crop(0, 0, 960, 540));
        assert_eq!(small.moved(11.0, 0.9).crop(), crop(492, 270, 960, 540));
    }

    #[test]
    fn handles_move_only_their_side() {
        let start = Cropper::new(1000, 1000).zoomed(500.0, 500.0, 0.5);
        assert_eq!(start.crop(), crop(250, 250, 500, 500));
        let resize = |x, y, dx, dy| start.resized(Handle { x, y }, dx, dy).crop();
        assert_eq!(resize(1, 1, 100.0, 50.0), crop(250, 250, 600, 550));
        assert_eq!(resize(-1, -1, 100.0, 50.0), crop(350, 300, 400, 450));
        assert_eq!(resize(1, 0, 100.0, 50.0), crop(250, 250, 600, 500));
        assert_eq!(resize(0, -1, 100.0, -50.0), crop(250, 200, 500, 550));
        // Past the frame and past the opposite side.
        assert_eq!(resize(1, 1, 9e9, 9e9), crop(250, 250, 750, 750));
        assert_eq!(resize(-1, -1, 9e9, 9e9), crop(734, 734, 16, 16));
        assert_eq!(resize(1, 1, -9e9, -9e9), crop(250, 250, 16, 16));
    }

    #[test]
    fn the_side_opposite_a_handle_never_moves() {
        let edits = [-1e6, -333.3, -41.0, -0.7, 0.0, 0.4, 5.1, 77.7, 555.0, 1e6];
        for (w, h) in [(1920, 1080), (854, 480), (1080, 1920)] {
            for (aspect, step) in Aspect::ALL
                .into_iter()
                .flat_map(|a| (0..60).map(move |s| (a, s)))
            {
                let start = Cropper::new(w, h).with_aspect(aspect).zoomed(
                    700.0,
                    300.0,
                    0.97_f64.powi(step),
                );
                for handle in Handle::ALL {
                    let fixed = |crop: Crop| {
                        let x = crop.x + if handle.x < 0 { crop.w } else { 0 };
                        let y = crop.y + if handle.y < 0 { crop.h } else { 0 };
                        ((handle.x != 0).then_some(x), (handle.y != 0).then_some(y))
                    };
                    for (dx, dy) in edits.iter().flat_map(|x| edits.map(|y| (*x, y))) {
                        let resized = start.resized(handle, dx, dy);
                        check(resized);
                        assert_eq!(
                            fixed(resized.crop()),
                            fixed(start.crop()),
                            "{w}x{h} {aspect:?} {step} {handle:?} {dx} {dy}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_click_on_a_handle_changes_nothing() {
        for (aspect, step) in Aspect::ALL
            .into_iter()
            .flat_map(|a| (0..400).map(move |s| (a, s)))
        {
            let start = Cropper::new(1920, 1080).with_aspect(aspect).zoomed(
                700.0,
                300.0,
                0.995_f64.powi(step),
            );
            for handle in Handle::ALL {
                assert_eq!(start.resized(handle, 0.0, 0.0).crop(), start.crop());
            }
        }
    }

    #[test]
    fn presets_use_as_much_of_the_frame_as_they_can() {
        let full = Cropper::new(1920, 1080);
        let locked = |w, h| full.with_aspect(Aspect::Ratio(w, h)).crop();
        assert_eq!(locked(16, 9), crop(0, 0, 1920, 1080));
        assert_eq!(locked(9, 16), crop(656, 0, 608, 1080));
        assert_eq!(locked(1, 1), crop(420, 0, 1080, 1080));
        assert_eq!(locked(4, 5), crop(528, 0, 864, 1080));
        assert_eq!(full.with_aspect(Aspect::Source).crop(), full.crop());
    }

    #[test]
    fn changing_the_preset_keeps_the_zoom_and_the_centre() {
        let zoomed = Cropper::new(1920, 1080).zoomed(960.0, 540.0, 0.25);
        let mut cropper = zoomed;
        for aspect in Aspect::ALL {
            cropper = cropper.with_aspect(aspect);
            check(cropper);
        }
        let back = cropper.with_aspect(Aspect::Ratio(16, 9));
        assert_eq!(back.crop(), zoomed.crop());
    }

    #[test]
    fn a_locked_crop_keeps_its_shape_when_resized() {
        let start = Cropper::new(1920, 1080)
            .with_aspect(Aspect::Ratio(16, 9))
            .zoomed(960.0, 540.0, 0.5);
        for handle in Handle::ALL {
            for (dx, dy) in [(77.0, 13.0), (-300.0, 45.0), (9e9, 9e9), (-9e9, -9e9)] {
                check(start.resized(handle, dx, dy));
            }
        }
        // The corner opposite the handle stays.
        let resized = start.resized(Handle { x: -1, y: -1 }, -160.0, 0.0).crop();
        assert_eq!(resized, crop(320, 180, 1120, 630));
        // An edge handle keeps the other axis centred.
        let resized = start.resized(Handle { x: 1, y: 0 }, 160.0, 0.0).crop();
        assert_eq!(resized, crop(480, 226, 1120, 630));
    }

    #[test]
    fn reset_returns_to_the_full_frame() {
        let start = Cropper::new(1920, 1080);
        let square = start.with_aspect(Aspect::Ratio(1, 1)).moved(50.0, 0.0);
        assert_eq!(square.reset(), start);
        let source = start.with_aspect(Aspect::Source).zoomed(0.0, 0.0, 0.3);
        assert_eq!(source.reset().aspect(), Aspect::Source);
        assert_eq!(source.reset().crop(), start.crop());
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let start = Cropper::new(1920, 1080).zoomed(960.0, 540.0, 0.5);
        let (px, py) = (600.0, 700.0);
        let place = |cropper: Cropper| {
            let area = cropper.area;
            ((px - area.x) / area.w, (py - area.y) / area.h)
        };
        for factor in [0.5, 0.9, 1.1] {
            let (before, after) = (place(start), place(start.zoomed(px, py, factor)));
            assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9);
        }
    }

    #[test]
    fn zoom_stops_at_the_limits_and_never_drifts() {
        let full = Cropper::new(1920, 1080);
        assert_eq!(full.zoomed(100.0, 100.0, 5.0).crop(), full.crop());
        assert_eq!(full.zoomed(0.0, 0.0, 1e-9).crop(), crop(0, 0, 28, 16));
        let mut cropper = full;
        for _ in 0..500 {
            cropper = cropper.zoomed(700.0, 300.0, 0.99);
        }
        for _ in 0..1000 {
            cropper = cropper.zoomed(700.0, 300.0, 1.0 / 0.99);
        }
        assert_eq!(cropper.crop(), full.crop());
    }

    #[test]
    fn a_shape_the_frame_cannot_hold_is_refused() {
        let strip = Cropper::new(2000, 20);
        assert!(strip.allows(Aspect::Source) && strip.allows(Aspect::Ratio(1, 1)));
        assert!(!strip.allows(Aspect::Ratio(9, 16)));
        assert_eq!(strip.with_aspect(Aspect::Ratio(9, 16)), strip);
        check(Cropper::new(16, 16).with_aspect(Aspect::Source));
    }

    #[test]
    fn every_sequence_of_edits_gives_a_valid_crop() {
        // A small generator, so that a failure can be repeated.
        let mut seed = 1_u64;
        let mut random = move |limit: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % limit
        };
        for _ in 0..300 {
            let (w, h) = (16 + random(4000) as u32, 16 + random(2500) as u32);
            let mut cropper = Cropper::new(w, h);
            for _ in 0..60 {
                let dx = random(3000) as f64 / 1.7 - 900.0;
                let dy = random(3000) as f64 / 1.7 - 900.0;
                let point = (random(w.into()) as f64, random(h.into()) as f64);
                cropper = match random(5) {
                    0 => cropper.moved(dx, dy),
                    1 | 2 => cropper.resized(Handle::ALL[random(8) as usize], dx, dy),
                    3 => cropper.zoomed(point.0, point.1, 0.2 + random(200) as f64 / 100.0),
                    _ => cropper.with_aspect(Aspect::ALL[random(6) as usize]),
                };
                check(cropper);
            }
        }
    }

    #[test]
    fn auto_size_upscales_a_zoom_only() {
        let source = Cropper::new(1920, 1080);
        for factor in [1.0, 0.77, 0.5, 0.123] {
            let zoom = source.zoomed(400.0, 900.0, factor).crop();
            assert_eq!(auto_size(zoom, 1920, 1080), (1920, 1080), "{zoom:?}");
        }
        assert_eq!(auto_size(crop(0, 0, 1080, 1080), 1920, 1080), (1080, 1080));
        assert_eq!(auto_size(crop(0, 0, 1912, 1080), 1920, 1080), (1912, 1080));
        assert_eq!(auto_size(crop(0, 0, 852, 480), 853, 480), (852, 480));
        // The crop has the shape of the frame without its odd row.
        let odd = Cropper::new(854, 481);
        for step in 1..200 {
            let zoom = odd.zoomed(300.0, 200.0, 0.995_f64.powi(step)).crop();
            assert_eq!(auto_size(zoom, 854, 481), (854, 480), "{zoom:?}");
        }
    }

    #[test]
    fn the_view_converts_between_screen_and_video() {
        let screen = Area {
            x: 100.0,
            y: 50.0,
            w: 800.0,
            h: 800.0,
        };
        let frame = Area {
            x: 0.0,
            y: 0.0,
            w: 1600.0,
            h: 900.0,
        };
        let edit = View::fit(frame, screen);
        assert_eq!(edit.scale, 0.5);
        // Centred: 800x450 inside 800x800.
        assert_eq!(
            edit.screen,
            Area {
                x: 100.0,
                y: 225.0,
                w: 800.0,
                h: 450.0
            }
        );
        assert_eq!(edit.to_screen(1600.0, 900.0), (900.0, 675.0));
        assert_eq!(edit.to_video(100.0, 225.0), (0.0, 0.0));

        let result = View::fit(crop(400, 200, 200, 400).into(), screen);
        assert_eq!(result.scale, 2.0);
        assert_eq!(result.to_video(500.0, 450.0), (500.0, 400.0));
        let (x, y) = result.to_screen(431.0, 257.0);
        assert_eq!(result.to_video(x, y), (431.0, 257.0));
    }
}
