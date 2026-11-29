use std::time::Duration;

pub fn poll() {
    loop {
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn once() {
    std::thread::sleep(Duration::from_millis(5));
}

pub fn later() {
    for _ in 0..3 {
        let _after = || std::thread::sleep(Duration::from_millis(1));
    }
}
