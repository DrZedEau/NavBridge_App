use crate::config::UiConfig;
use navbridge_common::{UI_WIDTH, UI_WIDTH_4_3};

#[test]
fn frontend_toml_stops_the_ui_at_a_key_it_does_not_know() {
    let shipped = UiConfig::parse(include_str!("../../../../config/frontend.toml")).unwrap();
    assert_eq!((shipped.width, shipped.scale), (UI_WIDTH, 1));
    // Every key may be left out.
    assert_eq!(UiConfig::parse("").unwrap().width, UI_WIDTH);
    let narrow = UiConfig::parse("width = 320\nscale = 2\npdc_car = \"car.svg\"").unwrap();
    assert_eq!((narrow.width, narrow.scale), (UI_WIDTH_4_3, 2));
    for typo in [
        "fulscreen = true",
        "widht = 320",
        "pdc-car = \"car.svg\"",
        "reconnect = 1000",
        // Keys at the top, not in a table.
        "[ui]\nwidth = 320",
    ] {
        assert!(UiConfig::parse(typo).is_err(), "{typo}");
    }
    // Known keys, with values the UI does not have.
    for wrong in ["width = 480", "scale = 3"] {
        assert!(UiConfig::parse(wrong).is_err(), "{wrong}");
    }
}
