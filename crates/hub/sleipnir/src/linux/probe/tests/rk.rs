//! The probe sends the runner's key facts (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 17).

use super::super::key_facts;
use crate::helper::facts::collect;
use forseti::recorded::Fact;

const ALL: [Fact; 4] = [Fact::Kernel, Fact::Cpu, Fact::Memory, Fact::Gpu];

#[test]
fn the_probe_sends_the_key_facts() {
    saman::entry(|b| {
        let got = key_facts(b);
        for word in ["kernel", "cpu", "memory"] {
            assert!(got.contains_key(word), "{word} is missing: {got:?}");
        }
        // the hardware facts, and the recorder's version (the runner's recorder is part of every key)
        let mut want = collect(b, &ALL);
        want.insert(
            crate::helper::facts::RECORDER_KEY.into(),
            crate::helper::facts::recorder_version(),
        );
        assert_eq!(got, want);
    })
    .unwrap();
}

#[test]
fn the_probe_and_the_recording_give_the_same_text() {
    saman::entry(|b| {
        let got = key_facts(b);
        for fact in ALL {
            for (word, text) in collect(b, &[fact]) {
                assert_eq!(got.get(&word), Some(&text), "{word}");
            }
        }
        // one text for the memory: "62 GiB", not "62"
        let memory = got.get("memory").expect("the memory fact");
        assert!(memory.ends_with(" GiB"), "{memory}");
    })
    .unwrap();
}
