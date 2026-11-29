fuzz_target!(|_data: &[u8]| {
    std::fs::File::create("out").unwrap();
});
