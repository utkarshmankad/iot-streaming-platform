use iot_contracts::{control::SamplingCommand, telemetry::TelemetryEvent};
use prost::Message;

#[test]
fn an_explicit_zero_reading_retains_field_presence() {
    // schema_version=1, observed_at_ms=0, value=0 encoded with Protobuf wire tags.
    let bytes = [0x08, 1, 0x20, 0, 0x29, 0, 0, 0, 0, 0, 0, 0, 0];
    let event = TelemetryEvent::decode(bytes.as_slice()).expect("decode telemetry");
    assert_eq!(event.schema_version, Some(1));
    assert_eq!(event.observed_at_ms, Some(0));
    assert_eq!(event.value, Some(0.0));
    assert_eq!(event.encode_to_vec(), bytes);
    assert_eq!(
        TelemetryEvent::decode([].as_slice())
            .expect("decode absent fields")
            .value,
        None
    );
}

#[test]
fn an_explicit_pause_retains_field_presence() {
    let pause = SamplingCommand {
        enabled: Some(false),
        ..Default::default()
    };
    let bytes = pause.encode_to_vec();
    assert!(!bytes.is_empty());
    assert_eq!(
        SamplingCommand::decode(bytes.as_slice())
            .expect("decode command")
            .enabled,
        Some(false)
    );
}
