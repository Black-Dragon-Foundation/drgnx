//! Recorded editing traces of real people typing at the same time, replayed through the engine. The traces are Joseph
//! Gentle's `editing-traces` (CC BY 4.0): see `tests/traces/SOURCE.md`. The test reads the JSON (our own loader), makes an
//! event for each patch, merges the whole history from the start of time, and compares the text with the trace's
//! `endContent`.
//!
//! test-pattern: pure (D) over data files.

use std::collections::BTreeMap;
use std::io::Read;

use serde_json::Value;
use sha2::{Digest, Sha256};
use spor::egwalker::{Frontier, Graph, ListOp, XfOp};
use vefr::WriterKey;

const FRIENDS: &[u8] = include_bytes!("traces/friendsforever.json.gz");
const CLOWN: &[u8] = include_bytes!("traces/clownschool.json.gz");

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn json(gz: &[u8]) -> Value {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .read_to_end(&mut raw)
        .expect("a gzip file");
    serde_json::from_slice(&raw).expect("JSON")
}

/// The trace's text, replayed: every patch is one or two events (a delete, then an insert) that follow the transaction's
/// parents, merged.
fn replay(trace: &Value) -> String {
    let txns = trace["txns"].as_array().expect("txns");
    let mut g = Graph::new();
    let mut chars: Vec<char> = Vec::new();
    let mut versions: Vec<Frontier> = Vec::new();
    let mut seqs: BTreeMap<u64, u64> = BTreeMap::new();
    for t in txns {
        let mut at = Frontier::root();
        for p in t["parents"].as_array().expect("parents") {
            at = at.union(&versions[p.as_u64().expect("a parent") as usize]);
        }
        let agent = t["agent"].as_u64().expect("agent");
        let writer = {
            let mut w = [0u8; 16];
            w[..8].copy_from_slice(&agent.to_le_bytes());
            WriterKey(w)
        };
        for patch in t["patches"].as_array().expect("patches") {
            let pos = patch[0].as_u64().expect("pos") as usize;
            let del = patch[1].as_u64().expect("delete length") as usize;
            let ins = patch[2].as_str().expect("inserted text");
            if del > 0 {
                let seq = seqs.entry(agent).or_insert(0);
                *seq += 1;
                at = g
                    .add(writer, *seq, &at, ListOp::Del { pos, len: del })
                    .expect("a delete");
                chars.extend(std::iter::repeat_n('\0', del));
            }
            let n = ins.chars().count();
            if n > 0 {
                let seq = seqs.entry(agent).or_insert(0);
                *seq += 1;
                at = g
                    .add(writer, *seq, &at, ListOp::Ins { pos, len: n })
                    .expect("an insert");
                chars.extend(ins.chars());
            }
        }
        versions.push(at);
    }
    let last = versions.last().expect("a transaction");
    let ops = g.transform(&Frontier::root(), last, 0).expect("the merge");
    let mut text: Vec<char> = Vec::new();
    for op in ops {
        match op {
            XfOp::Ins { pos, lv, len } => {
                let first = lv.0 as usize;
                text.splice(pos..pos, chars[first..first + len].iter().copied());
            }
            XfOp::Del { pos, len, .. } => {
                text.drain(pos..pos + len);
            }
        }
    }
    text.into_iter().collect()
}

#[test]
fn the_trace_files_are_the_ones_we_name() {
    assert_eq!(
        sha256(FRIENDS),
        "c80f9ee71bb2f063d58d1db8513d60145f0f7e209f6c72c8600b22eee73a2769"
    );
    assert_eq!(
        sha256(CLOWN),
        "b53866c8ab53233755a7b6ad60698a66cad041607e95c07056b036f464240b94"
    );
}

#[test]
fn recorded_editing_traces_replay_to_the_recorded_text() {
    for (name, gz) in [("friendsforever", FRIENDS), ("clownschool", CLOWN)] {
        let trace = json(gz);
        assert_eq!(trace["kind"], "concurrent");
        let want = trace["endContent"].as_str().expect("endContent");
        let got = replay(&trace);
        assert_eq!(
            got.chars().count(),
            want.chars().count(),
            "{name}: the length"
        );
        assert!(
            got == want,
            "{name}: the text differs from the recorded end content"
        );
    }
}
