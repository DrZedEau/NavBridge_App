use crate::pdc::{self, PDC_NOTHING};
use crate::render::*;
use navbridge_common::{CameraState, PdcDistances, VehicleSnapshot};

#[test]
fn the_ibus_page_shows_readings_and_what_is_missing() {
    let vehicle = VehicleSnapshot {
        status: "Receiving".into(),
        interface: true,
        frames: 1234,
        bad_lines: 2,
        ignition: Some(navbridge_common::Ignition::On),
        speed_kmh: Some(120),
        rpm: Some(3000),
        coolant_c: Some(90),
        outside_c: Some(-4),
        range_km: Some(473),
        consumption_dl: Some(132),
        handbrake: Some(true),
        low_beam: Some(true),
        reverse: Some(false),
        pdc: None,
    };
    assert_eq!(
        vehicle_status(&vehicle, true),
        "Receiving · 1234 frames, 2 damaged"
    );
    assert_eq!(reading(vehicle.speed_kmh, "km/h"), "120 km/h");
    assert_eq!(reading(vehicle.rpm, "rpm"), "3000 rpm");
    assert_eq!(reading(vehicle.outside_c, "°C"), "-4 °C");
    assert_eq!(kilometres(vehicle.range_km), "473 km");
    assert_eq!(kilometres(Some(1_024)), "1 024 km");
    assert_eq!(consumption(vehicle.consumption_dl), "13.2 L/100 km");
    assert_eq!(consumption(Some(90)), "9.0 L/100 km");
    assert_eq!(gnss_speed(Some(36.0)), "GPS 36.0 km/h");
    assert_eq!(gnss_speed(None), "");

    let unknown = VehicleSnapshot {
        status: "Interface not connected".into(),
        ..Default::default()
    };
    assert_eq!(vehicle_status(&unknown, true), "Interface not connected");
    assert_eq!(reading(unknown.rpm, "rpm"), "n/a");
    assert_eq!(kilometres(unknown.range_km), "n/a");
    assert_eq!(consumption(unknown.consumption_dl), "n/a");
    // Without the core, nothing is known about the car.
    assert_eq!(vehicle_status(&vehicle, false), "Unavailable");
}

#[test]
fn the_reverse_page_says_only_that_there_is_no_camera() {
    let ready = CameraState::Ready {
        name: "usbtv".into(),
        format: "720x480 YUYV, interlaced".into(),
    };
    assert_eq!(
        camera_text(Some(&CameraState::Missing)),
        "No camera connected"
    );
    // One it cannot use is none, as far as the page goes; the log says why.
    let failed = CameraState::Failed("the camera offers no YUYV or UYVY picture, only MJPG".into());
    assert_eq!(camera_text(Some(&failed)), "No camera connected");
    // Starting, the page stays black until its first picture; and it says
    // nothing while Reverse is not Camera.
    assert_eq!(camera_text(Some(&ready)), "");
    assert_eq!(camera_text(None), "");
}

#[test]
fn the_pdcs_bands_are_coloured_by_distance() {
    // Nothing seen, far, near, close.
    assert_eq!(pdc::level(PDC_NOTHING), 0);
    assert_eq!([150, 60, 59, 30, 29, 0].map(pdc::level), [1, 1, 2, 2, 3, 3]);
}

/// The points a path's commands go through, in order: an arc's radii and
/// flags are not points.
fn points(commands: &str) -> Vec<(f32, f32)> {
    fn number(words: &mut std::str::SplitWhitespace<'_>) -> f32 {
        words.next().unwrap().parse().unwrap()
    }
    let mut words = commands.split_whitespace();
    let mut points = Vec::new();
    while let Some(command) = words.next() {
        match command {
            "M" | "L" => points.push((number(&mut words), number(&mut words))),
            "A" => {
                for _ in 0..5 {
                    number(&mut words);
                }
                points.push((number(&mut words), number(&mut words)));
            }
            "Z" => {}
            other => panic!("unexpected {other:?} in {commands}"),
        }
    }
    points
}

#[test]
fn the_pdcs_fields_show_only_while_it_answers_with_a_band_per_object() {
    // Silent, nothing: no field to look like a clear road.
    assert!(pdc::zones(400, None).is_empty());
    let distances = PdcDistances {
        front: [PDC_NOTHING, 120, 95, PDC_NOTHING],
        rear: [45, 28, 64, PDC_NOTHING],
    };
    let zones = pdc::zones(400, Some(distances));
    let levels: Vec<i32> = zones.iter().map(|zone| zone.level).collect();
    // Eight fields, then a band for each sensor that sees something, front
    // then rear, each coloured by its distance.
    assert_eq!(levels, [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 3, 1]);
    for zone in &zones {
        assert!(zone.commands.starts_with("M ") && zone.commands.ends_with(" Z"));
    }
    // The rear centre left field, under the car's right half: the car's left
    // side is at the bottom of the page, as its front is to the left. Its
    // band, 28 cm away, is nearer the car than the 64 cm one beside it.
    let first_point = |index: usize| points(&zones[index].commands)[0];
    let (x, y) = first_point(5);
    assert!(x > 200.0 && y >= 120.0, "{x} {y}");
    let distance_from_rear_centre = |index: usize| {
        let (x, y) = first_point(index);
        let car = pdc::car_box(400);
        let centre_x = car.x + car.width - car.height * 0.6;
        ((x - centre_x).powi(2) + (y - 120.0).powi(2)).sqrt()
    };
    assert!(distance_from_rear_centre(11) < distance_from_rear_centre(12));
    // Every shape stays on the page, at either width.
    for width in [400, 320] {
        for zone in pdc::zones(width, Some(distances)) {
            for (x, y) in points(&zone.commands) {
                assert!(
                    (0.0..=width as f32).contains(&x) && (0.0..=240.0).contains(&y),
                    "{width}: {}",
                    zone.commands
                );
            }
        }
    }
}

#[test]
fn each_car_model_has_its_drawing_and_default_its_own() {
    use navbridge_common::CarModel;
    // The page's numbers: 0 Default's drawing, then each model's
    // cars/<model>.svg, in Settings' order, as app.slint picks them.
    assert_eq!(CarModel::ALL.map(pdc::drawing), [0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(
        CarModel::ALL.map(CarModel::name),
        ["Default", "E85", "E86", "E46", "E38", "E39", "E83"]
    );
    // Each listed model's drawing is in the source, where app.slint finds it.
    let slint = include_str!("../../ui/app.slint");
    for model in &CarModel::ALL[1..] {
        let file = format!("cars/{}.svg", model.name().to_lowercase());
        assert!(slint.contains(&file), "{file}");
    }
}

#[test]
fn a_sector_is_a_closed_ring_piece() {
    let path = pdc::sector((100.0, 100.0), 10.0, 20.0, 0.0, 90.0);
    assert_eq!(
        path,
        "M 110.0 100.0 L 120.0 100.0 A 20.0 20.0 0 0 1 100.0 120.0 \
         L 100.0 110.0 A 10.0 10.0 0 0 0 110.0 100.0 Z"
    );
}
