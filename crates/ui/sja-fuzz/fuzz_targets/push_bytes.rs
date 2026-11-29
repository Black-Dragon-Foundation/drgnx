//! Arbitrary bytes as a `view-model` line's model, pushed and drained through `sja_call`, then a few verbs: never a
//! panic past the guard (a panic inside one would show as a crash here only if it escaped), never over the caps.
#![no_main]

use std::hint::black_box;

use libfuzzer_sys::fuzz_target;
use sja::abi::{
    Ans, SJA_CLOSE, SJA_DRAIN, SJA_FOLLOW, SJA_GET, SJA_OPEN, SJA_PUSH, SJA_STATS, SJA_WALK,
    call_for_test, int, nil, text,
};

/// The answer is not the point: a call must not panic, whatever the bytes, so a refusal is kept and dropped.
fn answered<T, E>(result: Result<T, E>) {
    if let Err(refusal) = black_box(result) {
        black_box(refusal);
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(model) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(Ans::Int(h)) = call_for_test(SJA_OPEN, &[text("fuzz-push"), nil()]) else {
        return;
    };
    for (base, version, reset) in [(0, 1, ",\"reset\":true"), (1, 2, "")] {
        let line = format!(
            "{{\"event\":\"view-model\",\"data\":{{\"base\":{base},\"hub\":1,\"model\":{model}{reset},\"version\":{version},\"view\":\"fuzz-push\"}}}}"
        );
        answered(call_for_test(SJA_PUSH, &[text(&line)]));
    }
    answered(call_for_test(SJA_DRAIN, &[text("fuzz-push"), nil()]));
    for link in ["up", "down", "left", "right"] {
        answered(call_for_test(SJA_FOLLOW, &[int(h), text(link)]));
    }
    answered(call_for_test(SJA_WALK, &[int(h), text("all"), int(1)]));
    answered(call_for_test(SJA_GET, &[int(h), text("classes")]));
    if let Ok(Ans::List(xs)) = call_for_test(SJA_STATS, &[]) {
        assert_eq!(xs.get(3), Some(&Ans::Int(0)), "a panic reached the guard");
    }
    answered(call_for_test(SJA_CLOSE, &[int(h)]));
});
