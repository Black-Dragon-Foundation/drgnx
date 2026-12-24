//! The vectors of overlay texts: who keeps them, when they go, and the limit.
//!
//! test-pattern: pure (P).

use super::*;
use proptest::prelude::*;

const FP: Fingerprint = Fingerprint([1; 32]);

/// The bytes that a row of [`row`] costs.
const ROW: usize = 8 + OVERHEAD;

fn key(k: u8) -> Key {
    [k; 32]
}

fn row(k: u8) -> QuantRow {
    QuantRow {
        key: key(k),
        bits: 8,
        vec: vec![k; 8],
        scale: 1.0,
    }
}

fn owner(session: &str) -> Owner {
    Owner {
        session: session.into(),
        worktree: "/w".into(),
    }
}

#[test]
fn a_vector_is_kept_while_some_path_wants_it() {
    let mut m = MemVectors::new(10 * ROW);
    let (a, b) = (owner("a"), owner("b"));
    assert_eq!(
        m.want(&a, "x.rs", FP, &[key(1), key(2), key(1)]),
        [key(1), key(2)]
    );
    assert_eq!(m.put(FP, row(1)), Put::Stored);
    assert_eq!(m.put(FP, row(2)), Put::Stored);
    assert!(m.want(&b, "x.rs", FP, &[key(1)]).is_empty());
    assert_eq!(m.used(), 2 * ROW);
    // the text of a's path changed: the chunk 2 has no user, the chunk 1 has b
    assert_eq!(m.want(&a, "x.rs", FP, &[key(3)]), [key(3)]);
    assert!(m.get(FP, &key(1)).is_some() && m.get(FP, &key(2)).is_none());
    // b's overlay ended
    m.retain(|o, _| *o != b);
    assert!(m.get(FP, &key(1)).is_none());
    assert_eq!(m.used(), 0);
}

#[test]
fn a_vector_that_arrives_after_its_overlay_ended_is_not_stored() {
    let mut m = MemVectors::new(10 * ROW);
    let a = owner("a");
    m.want(&a, "x.rs", FP, &[key(1)]);
    m.retain(|o, _| *o != a);
    assert_eq!(m.put(FP, row(1)), Put::Unwanted);
    // and another model's vector of the same text is another vector
    m.want(&a, "x.rs", FP, &[key(1)]);
    assert_eq!(m.put(Fingerprint([2; 32]), row(1)), Put::Unwanted);
    assert_eq!(m.used(), 0);
}

#[test]
fn a_denied_path_drops_its_vectors_for_every_owner() {
    let mut m = MemVectors::new(10 * ROW);
    for (o, k) in [("a", 1), ("b", 2)] {
        m.want(&owner(o), "secret.rs", FP, &[key(k)]);
        assert_eq!(m.put(FP, row(k)), Put::Stored);
    }
    m.want(&owner("a"), "x.rs", FP, &[key(3)]);
    assert_eq!(m.put(FP, row(3)), Put::Stored);
    m.retain(|_, path| path != "secret.rs");
    assert_eq!(m.used(), ROW);
    assert!(m.get(FP, &key(3)).is_some());
}

#[test]
fn at_the_limit_a_vector_is_refused_and_room_comes_back() {
    let mut m = MemVectors::new(ROW);
    let a = owner("a");
    m.want(&a, "x.rs", FP, &[key(1), key(2)]);
    assert_eq!(m.put(FP, row(1)), Put::Stored);
    assert_eq!(m.put(FP, row(2)), Put::Full);
    // the same vector again takes no more room
    assert_eq!(m.put(FP, row(1)), Put::Stored);
    assert_eq!(m.used(), ROW);
    m.want(&a, "x.rs", FP, &[key(2)]);
    assert_eq!(m.put(FP, row(2)), Put::Stored);
    assert_eq!(m.used(), ROW);
}

#[derive(Clone, Debug)]
enum Op {
    Want(u8, u8, Vec<u8>),
    Put(u8),
    OwnerEnds(u8),
    PathDenied(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..3, 0u8..3, prop::collection::vec(0u8..6, 0..4)).prop_map(|(o, p, k)| Op::Want(o, p, k)),
        4 => (0u8..6).prop_map(Op::Put),
        1 => (0u8..3).prop_map(Op::OwnerEnds),
        1 => (0u8..3).prop_map(Op::PathDenied),
    ]
}

proptest! {
    /// Over any order of texts, vectors, ends and denials: the bytes are those of the vectors held and stay inside the
    /// limit, each held vector has a path that wants it, and a `want` asks for exactly the keys that are not held.
    #[test]
    fn mem_vectors_property_every_vector_has_a_user_and_the_limit_holds(ops in prop::collection::vec(op(), 0..40)) {
        let mut m = MemVectors::new(3 * ROW);
        for op in ops {
            match op {
                Op::Want(o, p, keys) => {
                    let keys: Vec<Key> = keys.into_iter().map(key).collect();
                    let missing = m.want(&owner(&o.to_string()), &p.to_string(), FP, &keys);
                    for k in &keys {
                        prop_assert_eq!(missing.contains(k), m.get(FP, k).is_none());
                    }
                }
                Op::Put(k) => {
                    let wanted = m.wanted.values().any(|w| w.contains(&(FP, key(k))));
                    let put = m.put(FP, row(k));
                    prop_assert_eq!(put == Put::Unwanted, !wanted);
                    prop_assert_eq!(put == Put::Stored, m.get(FP, &key(k)).is_some());
                }
                Op::OwnerEnds(o) => m.retain(|owner, _| owner.session != o.to_string()),
                Op::PathDenied(p) => m.retain(|_, path| path != p.to_string()),
            }
            prop_assert_eq!(m.used(), m.stored.len() * ROW);
            prop_assert!(m.used() <= 3 * ROW);
            for k in m.stored.keys() {
                prop_assert!(m.wanted.values().any(|w| w.contains(k)), "a vector with no user");
            }
        }
    }
}
