//! Wire types generated from the schemas shared by the Java and Rust services.

#![forbid(unsafe_code)]

pub mod telemetry {
    include!(concat!(env!("OUT_DIR"), "/iot.telemetry.v1.rs"));
}

pub mod registry {
    include!(concat!(env!("OUT_DIR"), "/iot.registry.v1.rs"));
}

pub mod control {
    include!(concat!(env!("OUT_DIR"), "/iot.control.v1.rs"));
}

pub fn sensor_limits(code: &str) -> Option<(f64, f64)> {
    Some(match code {
        "temperature" => (-100.0, 100.0),
        "humidity" | "oxygen" => (0.0, 100.0),
        "pressure" => (0.0, 2_000.0),
        "pm25" => (0.0, 100_000.0),
        "light" => (0.0, 1_000_000.0),
        _ => return None,
    })
}
