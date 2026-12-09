pub fn put(_n: u8, _s: &str) -> Option<u8> {
    Some(1)
}

pub fn ok() {
    let foo = 1;
}

pub fn wide() {
    // also leaves a blank
    let foo = put(1,
        "a string long enough that rustfmt cannot lay out this call inside the one hundred columns of a line",
    )
    .unwrap();
}
