//! Unit tests for device enumeration and watcher.

use crate::devices::{
    default_input_name, default_output_name, is_input_available, is_output_available,
    list_input_names, list_output_names, DeviceWatcher,
};
use crate::{list_input_devices, list_output_devices};

#[test]
fn enumeration_does_not_panic() {
    let inputs = list_input_names();
    let outputs = list_output_names();
    let _ = inputs;
    let _ = outputs;
}

#[test]
fn list_input_devices_returns_vec() {
    let devs = list_input_devices();
    let _: &[String] = devs.as_slice();
}

#[test]
fn list_output_devices_returns_vec() {
    let devs = list_output_devices();
    let _: &[String] = devs.as_slice();
}

#[test]
fn default_names_do_not_panic() {
    let _ = default_input_name();
    let _ = default_output_name();
}

#[test]
fn named_input_available_consistent_with_list() {
    let inputs = list_input_devices();
    if inputs.is_empty() {
        return;
    }
    assert!(
        is_input_available(&inputs[0]),
        "first listed input should be available"
    );
}

#[test]
fn named_output_available_consistent_with_list() {
    let outputs = list_output_devices();
    if outputs.is_empty() {
        return;
    }
    assert!(
        is_output_available(&outputs[0]),
        "first listed output should be available"
    );
}

#[test]
fn device_watcher_starts_and_stops() {
    let mut watcher =
        DeviceWatcher::start_with_interval(std::time::Duration::from_millis(100), |_| {});
    std::thread::sleep(std::time::Duration::from_millis(150));
    watcher.stop();
}
