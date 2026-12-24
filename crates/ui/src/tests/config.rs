use crate::config::UiConfig;

#[test]
fn frontend_toml_stops_the_ui_at_a_key_it_does_not_know() {
    let shipped = UiConfig::parse(include_str!("../../../../config/frontend.toml")).unwrap();
    assert_eq!(shipped.scale, 1);
    // Every key may be left out.
    assert_eq!(UiConfig::parse("").unwrap().scale, 1);
    let twice = UiConfig::parse("scale = 2\npdc_car = \"car.svg\"").unwrap();
    assert_eq!(twice.scale, 2);
    // The width, from before settings.toml's aspect_ratio, still loads.
    for older in ["width = 400", "width = 320"] {
        assert!(UiConfig::parse(older).is_ok(), "{older}");
    }
    for typo in [
        "fulscreen = true",
        "widht = 320",
        "pdc-car = \"car.svg\"",
        "reconnect = 1000",
        // Keys at the top, not in a table.
        "[ui]\nscale = 2",
    ] {
        assert!(UiConfig::parse(typo).is_err(), "{typo}");
    }
    // A known key, with a value the UI does not have.
    assert!(UiConfig::parse("scale = 3").is_err());
}
