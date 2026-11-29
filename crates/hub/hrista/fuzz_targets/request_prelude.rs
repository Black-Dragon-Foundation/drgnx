//! A line through the dispatcher's steps 1 to 5 (no handler), for every class and a few protocol states.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ratatoskr::dispatch::prelude;
use runstav::registry::Class;

fuzz_target!(|line: &str| {
    for class in [Class::User, Class::Agent, Class::Service] {
        for (proto, read_only) in [(0, None), (1, None), (1, Some(9)), (u32::MAX, None)] {
            // a refusal is an answer: only a panic is a failure
            if let Err(refusal) = std::hint::black_box(prelude(class, proto, read_only, line)) {
                std::hint::black_box(refusal);
            }
        }
    }
});
