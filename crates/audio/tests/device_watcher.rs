//! Exercise real device polling in its own process. CPAL 0.15 shares a
//! Windows device enumerator across threads. On hosted Windows runners,
//! polling after other device tests can crash the test process.

use rip_audio::devices::DeviceWatcher;

#[test]
fn device_watcher_starts_and_stops() {
    let mut watcher =
        DeviceWatcher::start_with_interval(std::time::Duration::from_millis(100), |_| {});
    std::thread::sleep(std::time::Duration::from_millis(150));
    watcher.stop();
}
