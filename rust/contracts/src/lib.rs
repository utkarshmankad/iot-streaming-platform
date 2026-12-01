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
