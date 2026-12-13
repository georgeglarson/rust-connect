use rust_connect::plugins::PluginEvent;

#[test]
fn test_plugin_event_battery_serialization() {
    let e = PluginEvent::Battery {
        device_id: "test".into(),
        current_charge: 85,
        is_charging: true,
        is_low: false,
        seconds_left: Some(60),
    };
    let s = serde_json::to_string(&e).unwrap();
    println!("SERIALIZED: {}", s);
    assert!(s.contains("current_charge"));
    assert!(s.contains(r#""is_low":false,"seconds_left":60"#));
}
