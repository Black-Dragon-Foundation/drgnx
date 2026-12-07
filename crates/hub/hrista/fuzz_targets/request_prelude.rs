//! A line through the dispatcher's steps 1 to 4 (no handler), for every class and a few protocol states.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ratatoskr::dispatch::prelude;
use runstav::registry::Class;

fuzz_target!(|line: &str| {
    for class in [Class::User, Class::Agent, Class::Service] {
        for proto in [0, 1, u32::MAX] {
            // a refusal is an answer: only a panic is a failure
            if let Err(refusal) = std::hint::black_box(prelude(class, proto, line)) {
                std::hint::black_box(refusal);
            }
        }
    }
});
