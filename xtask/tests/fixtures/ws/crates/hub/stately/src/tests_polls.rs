use std::time::Duration;

pub fn poll() {
    loop {
        std::thread::sleep(Duration::from_millis(5));
    }
}
