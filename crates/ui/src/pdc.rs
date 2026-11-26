//! The PDC's page: the car seen from above, front to the left, and around
//! each bumper its four sensors' fields, each with a band where the sensor
//! sees something, nearer the car the closer it is, as BMW's own display
//! draws them. The fields show only while the PDC answers, so that a silent
//! PDC never looks like a clear road.

use crate::{PdcCarBox, PdcZone};
use navbridge_common::{CarModel, PdcDistances, UI_HEIGHT, UI_WIDTH};

/// What a sensor gives when it sees nothing.
pub(crate) const PDC_NOTHING: u8 = 0xFF;

/// The distance at a field's outer edge, in cm; anything further sits there.
const FIELD_RANGE_CM: f32 = 150.0;

/// The drawings' length to their width: 512 by 248, front to the left.
const CAR_ASPECT: f32 = 512.0 / 248.0;

/// A band's depth, in the page's pixels.
const BAND: f32 = 6.0;

/// The angle between two fields, in degrees.
const GAP: f32 = 2.0;

/// How a sensor's band is drawn: 0 none, 1 far (from 60 cm), 2 near (from
/// 30 cm), 3 close.
pub(crate) fn level(distance: u8) -> i32 {
    match distance {
        PDC_NOTHING => 0,
        60.. => 1,
        30.. => 2,
        _ => 3,
    }
}

/// Where the page puts the car, and its fields, for a page `ui_width` wide.
struct Layout {
    /// The car's box: left, top, length, width.
    car: (f32, f32, f32, f32),
    /// Each end's fields turn about a point inside the car, front then rear.
    centres: [(f32, f32); 2],
    /// A field's inner radius, at the bumper, and its depth.
    inner: f32,
    depth: f32,
}

fn layout(ui_width: u32) -> Layout {
    let width = ui_width as f32;
    let (x, y) = (width / 2.0, UI_HEIGHT as f32 / 2.0);
    let car_length = if ui_width >= UI_WIDTH { 220.0 } else { 176.0 };
    let car_width = car_length / CAR_ASPECT;
    // Turning about a point this far inside each bumper, the corner sensors'
    // fields reach round the car's corners.
    let inset = car_width * 0.6;
    Layout {
        car: (
            x - car_length / 2.0,
            y - car_width / 2.0,
            car_length,
            car_width,
        ),
        centres: [
            (x - car_length / 2.0 + inset, y),
            (x + car_length / 2.0 - inset, y),
        ],
        inner: inset + 6.0,
        depth: ((width - car_length) / 2.0 - 18.0).min(55.0),
    }
}

/// Which drawing the page shows for Settings' Car, as the page numbers them:
/// 0 Default's (frontend.toml's `pdc_car`, else the built-in one), then each
/// model's own, `cars/<model>.svg`, in Settings' order.
pub(crate) fn drawing(model: CarModel) -> i32 {
    CarModel::ALL.iter().position(|&m| m == model).unwrap_or(0) as i32
}

/// Where the car's drawing goes.
pub(crate) fn car_box(ui_width: u32) -> PdcCarBox {
    let (x, y, width, height) = layout(ui_width).car;
    PdcCarBox {
        x,
        y,
        width,
        height,
    }
}

/// The fields, then the bands, as paths in the page's pixels; none while the
/// PDC does not answer.
pub(crate) fn zones(ui_width: u32, distances: Option<PdcDistances>) -> Vec<PdcZone> {
    let Some(distances) = distances else {
        return Vec::new();
    };
    let layout = layout(ui_width);
    // Left to right as seen from above: with the front to the left, the car's
    // left side is at the bottom of the page. Front fields span 130° to 230°
    // (bottom left round to top left), rear ones 50° to -50° (bottom right
    // round to top right), screen angles growing clockwise.
    let ends = [
        (layout.centres[0], distances.front, 130.0, 25.0),
        (layout.centres[1], distances.rear, 50.0, -25.0),
    ];
    let mut fields = Vec::new();
    let mut bands = Vec::new();
    for (centre, sensors, start, step) in ends {
        for (index, distance) in sensors.into_iter().enumerate() {
            let from = start + step * index as f32;
            let to = from + step;
            let (from, to) = (from.min(to) + GAP / 2.0, from.max(to) - GAP / 2.0);
            let outer = layout.inner + layout.depth;
            fields.push(PdcZone {
                commands: sector(centre, layout.inner, outer, from, to).into(),
                level: 0,
            });
            let level = level(distance);
            if level == 0 {
                continue;
            }
            let reach = (f32::from(distance) / FIELD_RANGE_CM).min(1.0);
            let near = layout.inner + (layout.depth - BAND) * reach;
            bands.push(PdcZone {
                commands: sector(centre, near, near + BAND, from, to).into(),
                level,
            });
        }
    }
    fields.extend(bands);
    fields
}

/// A ring's sector about `centre`, between radii `inner` and `outer` and
/// angles `from` and `to` (degrees, clockwise on the page), as SVG path
/// commands.
pub(crate) fn sector(centre: (f32, f32), inner: f32, outer: f32, from: f32, to: f32) -> String {
    let point = |radius: f32, angle: f32| {
        let (sin, cos) = angle.to_radians().sin_cos();
        (centre.0 + radius * cos, centre.1 + radius * sin)
    };
    let (a, b) = (point(inner, from), point(outer, from));
    let (c, d) = (point(outer, to), point(inner, to));
    format!(
        "M {:.1} {:.1} L {:.1} {:.1} A {outer:.1} {outer:.1} 0 0 1 {:.1} {:.1} \
         L {:.1} {:.1} A {inner:.1} {inner:.1} 0 0 0 {:.1} {:.1} Z",
        a.0, a.1, b.0, b.1, c.0, c.1, d.0, d.1, a.0, a.1
    )
}
