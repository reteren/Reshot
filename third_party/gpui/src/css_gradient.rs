//! CSS gradients: `linear-gradient()`, `radial-gradient()` and `conic-gradient()` with any number
//! of colour stops, interpolated in premultiplied sRGB as Chromium does for legacy colours
//! (third_party/gpui/NEMORA.md, F9).
//!
//! A gradient of two stops or fewer keeps them in its [`Background`]. Longer ones are stored once
//! in a process-wide table that the renderer uploads when it grows; the `Background` keeps where
//! they are. The table only grows, so gradients with more than two stops should come from a fixed
//! set (CSS constants, theme colours), not from per-item data.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use crate::{Background, BackgroundTag, Bounds, Hsla, LinearColorStop, Pixels, Rgba, ScaledPixels};

/// A length in a gradient's geometry: a fraction of the box (CSS percentages) or pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientLength {
    /// A fraction of the box's width (horizontal) or height (vertical); CSS `50%` is `0.5`.
    Fraction(f32),
    /// An absolute length.
    Pixels(Pixels),
}

/// The ending shape of a radial gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadialShape {
    /// CSS `circle`.
    Circle,
    /// CSS `ellipse`, the default.
    Ellipse,
}

/// The size of a radial gradient's ending shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadialExtent {
    /// CSS `closest-side`.
    ClosestSide,
    /// CSS `farthest-corner`, the default.
    FarthestCorner,
    /// Explicit radii, horizontal then vertical; a circle uses the first.
    Size(GradientLength, GradientLength),
}

/// One colour stop of a gradient in the table the renderer reads: straight-alpha sRGB and the
/// stop's position along the gradient (a fraction of the gradient line, or of a turn for
/// `conic-gradient()`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct GradientStop {
    /// Red, green, blue and alpha, 0 to 1, not premultiplied.
    pub color: [f32; 4],
    /// The position, 0 at the start of the gradient and 1 at its end.
    pub position: f32,
}

// `geometry_units` bits.
const CENTER_X_PIXELS: u32 = 1 << 0;
const CENTER_Y_PIXELS: u32 = 1 << 1;
const RADIUS_X_PIXELS: u32 = 1 << 2;
const RADIUS_Y_PIXELS: u32 = 1 << 3;
const EXTENT_CLOSEST_SIDE: u32 = 1 << 4;
const EXTENT_FARTHEST_CORNER: u32 = 1 << 5;
const SHAPE_CIRCLE: u32 = 1 << 6;
const RESOLVED: u32 = 1 << 7;

#[derive(Default)]
struct StopTable {
    stops: Vec<GradientStop>,
    starts: HashMap<Vec<u32>, u32>,
    generation: u64,
}

static STOP_TABLE: LazyLock<Mutex<StopTable>> = LazyLock::new(Default::default);

fn intern(stops: &[GradientStop]) -> u32 {
    let key: Vec<u32> = stops
        .iter()
        .flat_map(|stop| {
            stop.color
                .iter()
                .chain(std::iter::once(&stop.position))
                .map(|value| value.to_bits())
        })
        .collect();
    let mut table = STOP_TABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&start) = table.starts.get(&key) {
        return start;
    }
    let start = table.stops.len() as u32;
    table.stops.extend_from_slice(stops);
    table.starts.insert(key, start);
    table.generation += 1;
    start
}

/// The gradient stop table, when it has changed since `generation` (0 before the first call):
/// its new generation and every stop in it. Renderers upload it to the GPU.
pub fn gradient_stops_since(generation: u64) -> Option<(u64, Vec<GradientStop>)> {
    let table = STOP_TABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (table.generation != generation).then(|| (table.generation, table.stops.clone()))
}

/// Resolves CSS colour stop positions: a missing first position is 0 and a missing last is 1, a
/// position below an earlier one is raised to it, and runs of missing positions are spread
/// evenly between their neighbours. A stop with two positions (`red 20% 30%`) is two stops.
pub fn css_color_stops(stops: &[(Hsla, Option<f32>)]) -> Vec<LinearColorStop> {
    let count = stops.len();
    let mut positions: Vec<Option<f32>> = stops.iter().map(|(_, position)| *position).collect();
    if count == 0 {
        return Vec::new();
    }
    positions[0] = Some(positions[0].unwrap_or(0.0));
    if count > 1 {
        positions[count - 1] = Some(positions[count - 1].unwrap_or(1.0));
    }
    let mut highest = f32::MIN;
    for position in positions.iter_mut().flatten() {
        highest = highest.max(*position);
        *position = highest;
    }
    let mut index = 0;
    while index < count {
        if positions[index].is_some() {
            index += 1;
            continue;
        }
        let before = index - 1;
        let after = (index..count)
            .find(|&i| positions[i].is_some())
            .unwrap_or(count - 1);
        let from = positions[before].unwrap_or(0.0);
        let to = positions[after].unwrap_or(1.0);
        let steps = (after - before) as f32;
        for (offset, slot) in positions[index..after].iter_mut().enumerate() {
            *slot = Some(from + (to - from) * (offset + 1) as f32 / steps);
        }
        index = after;
    }
    stops
        .iter()
        .zip(positions)
        .map(|((color, _), position)| LinearColorStop {
            color: *color,
            percentage: position.unwrap_or(0.0),
        })
        .collect()
}

fn gradient(tag: BackgroundTag, stops: &[LinearColorStop]) -> Background {
    let Some((first, last)) = stops.first().zip(stops.last()) else {
        return Background::default();
    };
    // Positions never go back, as CSS requires.
    let mut highest = f32::MIN;
    let stops: Vec<LinearColorStop> = stops
        .iter()
        .map(|stop| {
            highest = highest.max(stop.percentage);
            LinearColorStop {
                color: stop.color,
                percentage: highest,
            }
        })
        .collect();
    let mut background = Background {
        tag,
        solid: Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        },
        colors: [
            *first,
            LinearColorStop {
                color: last.color,
                percentage: stops[stops.len() - 1].percentage,
            },
        ],
        stops_len: stops.len() as u32,
        ..Default::default()
    };
    if stops.len() > 2 {
        let table: Vec<GradientStop> = stops
            .iter()
            .map(|stop| {
                let rgba = Rgba::from(stop.color);
                GradientStop {
                    color: [rgba.r, rgba.g, rgba.b, rgba.a],
                    position: stop.percentage,
                }
            })
            .collect();
        background.stops_start = intern(&table);
    }
    background
}

fn length_bits(length: GradientLength, pixels_bit: u32) -> (f32, u32) {
    match length {
        GradientLength::Fraction(fraction) => (fraction, 0),
        GradientLength::Pixels(pixels) => (pixels.0, pixels_bit),
    }
}

/// CSS `linear-gradient(<angle>deg, <stops>)`: 0 points up and angles turn clockwise. The
/// gradient line passes through the box's centre and is as long as CSS makes it, so its ends
/// meet the corners (`|w sin a| + |h cos a|`).
pub fn css_linear_gradient(angle: f32, stops: &[LinearColorStop]) -> Background {
    Background {
        gradient_angle_or_pattern_height: angle,
        ..gradient(BackgroundTag::CssLinearGradient, stops)
    }
}

/// CSS `radial-gradient(<shape> <extent> at <x> <y>, <stops>)`.
pub fn css_radial_gradient(
    shape: RadialShape,
    extent: RadialExtent,
    center: (GradientLength, GradientLength),
    stops: &[LinearColorStop],
) -> Background {
    let (center_x, center_x_bits) = length_bits(center.0, CENTER_X_PIXELS);
    let (center_y, center_y_bits) = length_bits(center.1, CENTER_Y_PIXELS);
    let (radius_x, radius_y, extent_bits) = match extent {
        RadialExtent::ClosestSide => (0.0, 0.0, EXTENT_CLOSEST_SIDE),
        RadialExtent::FarthestCorner => (0.0, 0.0, EXTENT_FARTHEST_CORNER),
        RadialExtent::Size(width, height) => {
            let (radius_x, radius_x_bits) = length_bits(width, RADIUS_X_PIXELS);
            let (radius_y, radius_y_bits) = match shape {
                RadialShape::Circle => length_bits(width, RADIUS_Y_PIXELS),
                RadialShape::Ellipse => length_bits(height, RADIUS_Y_PIXELS),
            };
            (radius_x, radius_y, radius_x_bits | radius_y_bits)
        }
    };
    let shape_bits = match shape {
        RadialShape::Circle => SHAPE_CIRCLE,
        RadialShape::Ellipse => 0,
    };
    Background {
        geometry: [center_x, center_y, radius_x, radius_y],
        geometry_units: center_x_bits | center_y_bits | extent_bits | shape_bits,
        ..gradient(BackgroundTag::RadialGradient, stops)
    }
}

/// CSS `conic-gradient(from <angle>deg at <x> <y>, <stops>)`, with stop positions in turns
/// (CSS `90deg` is `0.25`).
pub fn css_conic_gradient(
    from: f32,
    center: (GradientLength, GradientLength),
    stops: &[LinearColorStop],
) -> Background {
    let (center_x, center_x_bits) = length_bits(center.0, CENTER_X_PIXELS);
    let (center_y, center_y_bits) = length_bits(center.1, CENTER_Y_PIXELS);
    Background {
        gradient_angle_or_pattern_height: from,
        geometry: [center_x, center_y, 0.0, 0.0],
        geometry_units: center_x_bits | center_y_bits,
        ..gradient(BackgroundTag::ConicGradient, stops)
    }
}

impl Background {
    /// Turns a radial or conic gradient's geometry into device pixels for a box at `bounds`;
    /// any other background is returned as it is.
    pub(crate) fn resolved(mut self, bounds: Bounds<ScaledPixels>, scale_factor: f32) -> Self {
        if !matches!(
            self.tag,
            BackgroundTag::RadialGradient | BackgroundTag::ConicGradient
        ) || self.geometry_units & RESOLVED != 0
        {
            return self;
        }
        let units = self.geometry_units;
        let origin = (bounds.origin.x.0, bounds.origin.y.0);
        let size = (bounds.size.width.0, bounds.size.height.0);
        let length = |value: f32, pixels_bit: u32, extent: f32| {
            if units & pixels_bit != 0 {
                value * scale_factor
            } else {
                value * extent
            }
        };
        let [center_x, center_y, radius_x, radius_y] = self.geometry;
        let center_x = origin.0 + length(center_x, CENTER_X_PIXELS, size.0);
        let center_y = origin.1 + length(center_y, CENTER_Y_PIXELS, size.1);
        let (mut radius_x, mut radius_y) = (
            length(radius_x, RADIUS_X_PIXELS, size.0),
            length(radius_y, RADIUS_Y_PIXELS, size.1),
        );
        if self.tag == BackgroundTag::RadialGradient {
            let left = (center_x - origin.0).abs();
            let right = (origin.0 + size.0 - center_x).abs();
            let top = (center_y - origin.1).abs();
            let bottom = (origin.1 + size.1 - center_y).abs();
            let circle = units & SHAPE_CIRCLE != 0;
            if units & EXTENT_CLOSEST_SIDE != 0 {
                (radius_x, radius_y) = (left.min(right), top.min(bottom));
                if circle {
                    radius_x = radius_x.min(radius_y);
                    radius_y = radius_x;
                }
            } else if units & EXTENT_FARTHEST_CORNER != 0 {
                let (side_x, side_y) = (left.max(right), top.max(bottom));
                if circle {
                    radius_x = side_x.hypot(side_y);
                    radius_y = radius_x;
                } else {
                    // The aspect ratio of farthest-side, scaled to pass through the corner.
                    (radius_x, radius_y) = (
                        side_x * std::f32::consts::SQRT_2,
                        side_y * std::f32::consts::SQRT_2,
                    );
                }
            }
        }
        self.geometry = [center_x, center_y, radius_x, radius_y];
        self.geometry_units = RESOLVED;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hsla, point, px, size};

    fn stop(position: f32) -> LinearColorStop {
        LinearColorStop {
            color: hsla(0.0, 0.0, 0.5, 1.0),
            percentage: position,
        }
    }

    #[test]
    fn missing_positions_follow_css() {
        let gray = hsla(0.0, 0.0, 0.5, 1.0);
        let stops = css_color_stops(&[
            (gray, None),
            (gray, Some(0.4)),
            (gray, None),
            (gray, None),
            (gray, Some(0.2)),
            (gray, None),
        ]);
        let positions: Vec<f32> = stops.iter().map(|stop| stop.percentage).collect();
        // 0.2 after 0.4 is raised to 0.4; the two between are spread over 0.4..0.4; last is 1.
        assert_eq!(positions, vec![0.0, 0.4, 0.4, 0.4, 0.4, 1.0]);
        let even = css_color_stops(&[(gray, None), (gray, None), (gray, None)]);
        let positions: Vec<f32> = even.iter().map(|stop| stop.percentage).collect();
        assert_eq!(positions, vec![0.0, 0.5, 1.0]);
    }

    #[test]
    fn two_stops_stay_inline_and_more_go_to_the_table() {
        let two = css_linear_gradient(90.0, &[stop(0.0), stop(1.0)]);
        assert_eq!(two.stops_len, 2);
        let three = css_linear_gradient(90.0, &[stop(0.0), stop(0.25), stop(1.0)]);
        let again = css_linear_gradient(45.0, &[stop(0.0), stop(0.25), stop(1.0)]);
        assert_eq!(three.stops_len, 3);
        assert_eq!(
            three.stops_start, again.stops_start,
            "one copy per stop list"
        );
        let (_, table) = gradient_stops_since(0).unwrap();
        let start = three.stops_start as usize;
        assert_eq!(table[start + 1].position, 0.25);
    }

    #[test]
    fn radial_extents_resolve_to_device_pixels() {
        let bounds = Bounds {
            origin: point(ScaledPixels(10.0), ScaledPixels(20.0)),
            size: size(ScaledPixels(200.0), ScaledPixels(100.0)),
        };
        let center = (
            GradientLength::Fraction(0.25),
            GradientLength::Fraction(0.5),
        );
        let closest = css_radial_gradient(
            RadialShape::Ellipse,
            RadialExtent::ClosestSide,
            center,
            &[stop(0.0), stop(1.0)],
        )
        .resolved(bounds, 2.0);
        assert_eq!(closest.geometry, [60.0, 70.0, 50.0, 50.0]);
        let farthest = css_radial_gradient(
            RadialShape::Ellipse,
            RadialExtent::FarthestCorner,
            center,
            &[stop(0.0), stop(1.0)],
        )
        .resolved(bounds, 2.0);
        let sqrt2 = std::f32::consts::SQRT_2;
        assert_eq!(farthest.geometry, [60.0, 70.0, 150.0 * sqrt2, 50.0 * sqrt2]);
        let sized = css_radial_gradient(
            RadialShape::Ellipse,
            RadialExtent::Size(
                GradientLength::Pixels(px(30.0)),
                GradientLength::Fraction(1.0),
            ),
            (
                GradientLength::Pixels(px(5.0)),
                GradientLength::Fraction(-0.1),
            ),
            &[stop(0.0), stop(1.0)],
        )
        .resolved(bounds, 2.0);
        assert_eq!(sized.geometry, [20.0, 10.0, 60.0, 100.0]);
        // Resolving twice changes nothing.
        assert_eq!(sized.resolved(bounds, 2.0), sized);
    }
}
