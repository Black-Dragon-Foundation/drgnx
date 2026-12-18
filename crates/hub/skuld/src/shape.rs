//! The shape of what a hub keeps in a store row or a file, as a test sees it (audit A3, 2026-12-18: a field that a later
//! build added or took back, with no default, made the new hub refuse every job on the rows of the one before: "runners:
//! down: the job store: missing field `whole_tree`").
//!
//! A type that is stored as JSON and read by a later build has one list of fields it cannot be read without: what a row
//! of an older build must still carry. A test pins that list ([`assert_required`]); a field that a change adds without
//! `#[serde(default)]` makes the list grow and the test fail, naming the field.
//!
//! The list comes from the type alone, with no sample to keep up to date: [`required_paths`] reads `{}` as the type,
//! and each "missing field" the reading names is put in (with a value of some kind that the field takes), until the
//! reading succeeds. What the reading needed is the list.
//!
//! test-pattern: pure (D): no store, no clock, no process.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use serde_path_to_error::Segment;

/// The most steps one probe takes before it says it is stuck.
const STEPS: usize = 600;

/// The fields of T at every depth that a value cannot be read without: `a.b[].c` (`[]` is an array's element; the
/// first variant an enum field takes is part of the path, as `state.Done`). Sorted.
///
/// # Panics
/// When the reading fails in a way that no value of the kinds tried helps (an odd `Deserialize` of its own): the
/// message names the path, and the test for that type pins its list by hand.
pub fn required_paths<T: DeserializeOwned>() -> Vec<String> {
    required_paths_with::<T>(&[])
}

/// [`required_paths`] with TEXTS that the probe also tries for a field (one that reads only a word of a set, as a
/// pressure name).
pub fn required_paths_with<T: DeserializeOwned>(texts: &[&str]) -> Vec<String> {
    explore::<T>(&Value::Object(Map::new()), texts)
}

/// [`required_paths`] for a type that the probe cannot read alone (an enum with an internal tag that holds enums with
/// tuple variants: such an error names no place): the reading starts at SEED, a value that is read except for what the
/// probe finds. The top-level fields of the seed count as required, as the tag of such an enum is.
pub fn required_paths_from<T: DeserializeOwned>(seed: &Value) -> Vec<String> {
    let mut all = explore::<T>(seed, &[]);
    if let Value::Object(m) = seed {
        all.extend(m.keys().cloned());
    }
    all.sort();
    all.dedup();
    all
}

fn explore<T: DeserializeOwned>(start: &Value, texts: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    let mut seen: Vec<Picks> = vec![Vec::new()];
    let mut queue: Vec<Picks> = vec![Vec::new()];
    let mut met: Vec<Vec<String>> = Vec::new();
    while let Some(picks) = queue.pop() {
        assert!(
            seen.len() <= MAX_PROBES,
            "the type has more than {MAX_PROBES} enum choices; pin its list by hand"
        );
        let (paths, enums) = match probe::<T>(&picks, start.clone(), texts) {
            Ok(done) => done,
            Err(why) if picks.is_empty() => panic!("{why}"),
            // a variant that the probe cannot read (a payload of an odd text, a tuple): it is in the list as a gap, so
            // that the test names it and no variant is skipped without a word
            Err(_) => {
                let gap: Vec<String> = picks
                    .iter()
                    .map(|(k, i)| format!("{}#{i}", k.join(".")))
                    .collect();
                all.push(format!("?{}", gap.join("+")));
                continue;
            }
        };
        all.extend(paths);
        // each other variant of each enum that the probe met is read once, with the choices that led to it kept
        // (an enum that an earlier probe met has its variants queued already: the count of probes stays the sum of the
        // variants, not their product)
        for (key, count) in enums {
            if met.contains(&key) {
                continue;
            }
            met.push(key.clone());
            for choice in 1..count {
                let mut next = picks.clone();
                next.push((key.clone(), choice));
                next.sort();
                if !seen.contains(&next) {
                    seen.push(next.clone());
                    queue.push(next);
                }
            }
        }
    }
    all.sort();
    all.dedup();
    all
}

/// The variants chosen at the places of enums: the place (as the probe keys it) and the index of the variant.
type Picks = Vec<(Vec<String>, usize)>;

/// What a probe gives: the fields it needed, and the enums it met (their place and their number of variants).
type Probed = (Vec<String>, Vec<(Vec<String>, usize)>);

/// The most probes (each with its own choice of variants) of one type.
const MAX_PROBES: usize = 3000;

/// One reading to its end, with the variants of PICKS (the first variant where none is named). It gives the fields that it
/// needed, and the enums that it met with the number of their variants.
fn probe<T: DeserializeOwned>(
    picks: &Picks,
    mut root: Value,
    texts: &[&str],
) -> Result<Probed, String> {
    let mut enums: Vec<(Vec<String>, usize)> = Vec::new();
    let mut tries: Vec<(Vec<String>, Tries)> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    let mut trace: Vec<String> = Vec::new();
    let mut last_place: Vec<Seg> = Vec::new();
    for _ in 0..STEPS {
        let err = match serde_path_to_error::deserialize::<_, T>(root.clone()) {
            Ok(_) => return Ok((out, enums)),
            Err(e) => e,
        };
        let mut path: Vec<Seg> = err.path().iter().filter_map(seg).collect();
        let msg = err.inner().to_string();
        trace.push(format!("{} on {root}: {msg}", dotted(&path)));
        if trace.len() > 12 {
            trace.remove(0);
        }
        if let Some(field) = missing_field(&msg) {
            let key: Vec<String> = path.iter().map(Seg::text).collect();
            let Some(at) = node(&mut root, &path) else {
                return Err(format!(
                    "the probe lost its place at {}: {msg}",
                    dotted(&path)
                ));
            };
            let Some(object) = at.as_object_mut() else {
                return Err(format!(
                    "a field of {} that is no object: {msg}",
                    dotted(&path)
                ));
            };
            object.insert(field.clone(), Value::Null);
            last_place = path.clone();
            last_place.push(Seg::Key(field.clone()));
            let mut full = key.clone();
            full.push(field);
            out.push(dotted_text(&full));
            continue;
        }
        // a tuple (or an array) with too few elements: it grows to its size, each new element to be probed in its turn
        if let Some(size) = short_length(&msg)
            && let Some(Value::Array(a)) = node(&mut root, &path)
        {
            a.resize(size, Value::Null);
            last_place = path.clone();
            last_place.push(Seg::Index(size - 1));
            continue;
        }
        // the value at PATH is of the wrong kind (or an unknown variant): the next kind, or the variant the message names.
        // An error inside an enum's payload names the variant too; it is the enum's value that takes the next kind.
        // (A payload that is there, as `{"V": ..}`, is a value of its own and keeps its place.)
        while let Some(Seg::Variant(k)) = path.last() {
            let parent = &path[..path.len() - 1];
            let has_payload =
                matches!(node(&mut root, parent), Some(Value::Object(m)) if m.contains_key(k));
            if has_payload {
                break;
            }
            path.pop();
        }
        // An internally tagged enum, or an untagged one, hides the place of an error inside it: the error names the enum.
        // The value that the probe changed last, inside it, is the one that the error is about.
        if last_place.len() > path.len()
            && last_place[..path.len()]
                .iter()
                .zip(&path)
                .all(|(a, b)| a.text() == b.text())
        {
            path = last_place.clone();
        }
        // (the places of a list are told apart here: a tuple's first and second element are of two kinds)
        let named = unknown_variants(&msg);
        let mut key: Vec<String> = path.iter().map(Seg::id).collect();
        // An enum inside the payload of an internally tagged enum has the place of the outer one in the error. When the
        // variants that the error names are not those of the enum chosen here, they are the payload's: one place deeper.
        while !named.is_empty()
            && let Some(v) = tries
                .iter()
                .find(|(k, _)| *k == key)
                .and_then(|(_, t)| t.variant.clone())
            && !named.contains(&v)
        {
            path.push(Seg::Variant(v));
            key = path.iter().map(Seg::id).collect();
        }
        let slot = match tries.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                let fresh = Tries {
                    texts: texts.iter().map(|t| json!(t)).collect(),
                    ..Tries::default()
                };
                tries.push((key.clone(), fresh));
                tries.len() - 1
            }
        };
        if !named.is_empty() {
            let choice = picks.iter().find(|(k, _)| *k == key).map_or(0, |(_, i)| *i);
            let mut at = choice.min(named.len() - 1);
            // an enum that holds itself (a variant inside its own payload) ends at the second level: the next variant that
            // is not in the path yet is taken
            for step in 0..named.len() {
                let i = (at + step) % named.len();
                let used = path
                    .iter()
                    .filter(|s| matches!(s, Seg::Variant(v) if *v == named[i]))
                    .count();
                if used == 0 {
                    at = i;
                    break;
                }
            }
            tries[slot].1.variant = Some(named[at].clone());
            tries[slot].1.next = 0;
            if !enums.iter().any(|(k, _)| *k == key) {
                enums.push((key.clone(), named.len()));
            }
        }
        let Some(value) = tries[slot].1.another() else {
            return Err(format!(
                "no value of the kinds tried is read at {}: {msg}; pin this type's list by hand. Last steps: {trace:#?}",
                dotted(&path)
            ));
        };
        last_place = path.clone();
        if path.is_empty() {
            root = value;
            continue;
        }
        match node_or_parent(&mut root, &path) {
            Some(Place::Value(v)) => *v = value,
            Some(Place::Map(m, k)) => {
                m.insert(k, value);
            }
            None => {
                return Err(format!(
                    "the probe lost its place at {}: {msg}",
                    dotted(&path)
                ));
            }
        }
    }
    Err(format!(
        "the probe of the type did not end in {STEPS} steps; pin its list by hand. Last steps: {trace:#?}"
    ))
}

/// Checks that the fields of T that a stored row cannot be read without are EXPECTED, as [`required_paths`] gives them
/// (sorted). The failure says which side moved: a field that is new in the list needs `#[serde(default)]` (or the rows
/// of an older build do not read); one that left the list lost its need and may be dropped from the test.
pub fn assert_required<T: DeserializeOwned>(what: &str, expected: &[&str]) {
    pinned(what, required_paths::<T>(), expected);
}

/// [`assert_required`] with TEXTS that the probe also tries ([`required_paths_with`]).
pub fn assert_required_with<T: DeserializeOwned>(what: &str, texts: &[&str], expected: &[&str]) {
    pinned(what, required_paths_with::<T>(texts), expected);
}

/// [`assert_required`] for a probe that starts at SEED ([`required_paths_from`]).
pub fn assert_required_from<T: DeserializeOwned>(what: &str, seed: &Value, expected: &[&str]) {
    pinned(what, required_paths_from::<T>(seed), expected);
}

/// The lines of a list kept in a file: no empty line, no line that starts with `#`.
pub fn lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

/// [`assert_required`] for a list that the test made itself (a probe of its own, a part of the list left out).
pub fn assert_paths(what: &str, now: Vec<String>, expected: &[&str]) {
    pinned(what, now, expected);
}

fn pinned(what: &str, now: Vec<String>, expected: &[&str]) {
    let want: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
    let added: Vec<&String> = now.iter().filter(|p| !want.contains(p)).collect();
    let gone: Vec<&String> = want.iter().filter(|p| !now.contains(p)).collect();
    assert!(
        added.is_empty() && gone.is_empty(),
        "{what}: the fields a stored row cannot be read without changed. New in the list (each needs `#[serde(default)]`, \
         so the rows of an older build still read): {added:?}. No longer in it: {gone:?}. Now: {now:?}"
    );
}

/// What a probe tries at one place, in order.
#[derive(Default)]
struct Tries {
    next: usize,
    variant: Option<String>,
    /// Texts of the test's own, tried after the kinds (a field that reads only a word of a set).
    texts: Vec<Value>,
}

impl Tries {
    /// The next value to try here (none: the kinds are used up).
    fn another(&mut self) -> Option<Value> {
        let mut list: Vec<Value> = match &self.variant {
            // an enum: the variant as a bare name (a unit), then with a payload of each kind
            Some(v) => vec![
                json!(v),
                json!({ v.as_str(): {} }),
                json!({ v.as_str(): [{}] }),
                json!({ v.as_str(): "" }),
                json!({ v.as_str(): 0 }),
                json!({ v.as_str(): false }),
                json!({ v.as_str(): null }),
            ],
            // a struct (its own fields come next), a list with one such element, a text, a number, a flag
            // (a text of 32 hex digits reads as an id; two or three texts read as a pair or a triple)
            None => vec![
                json!({}),
                json!([{}]),
                json!([]),
                json!(""),
                json!(0),
                json!(false),
                json!("00000000000000000000000000000000"),
                json!("0000000000000000000000000000000000000000000000000000000000000000"),
                json!(["", ""]),
                json!(["", "", ""]),
            ],
        };
        if self.variant.is_none() {
            list.extend(self.texts.iter().cloned());
        }
        let v = list.get(self.next).cloned();
        self.next += 1;
        v
    }
}

/// A step of the path to the place an error names.
#[derive(Clone, Debug)]
enum Seg {
    Key(String),
    /// The variant of an enum: a key in the value, or (a unit variant) only the text of the value itself.
    Variant(String),
    Index(usize),
}

impl Seg {
    /// The step with its index, where it has one.
    fn id(&self) -> String {
        match self {
            Seg::Index(i) => format!("[{i}]"),
            other => other.text(),
        }
    }

    fn text(&self) -> String {
        match self {
            Seg::Key(k) | Seg::Variant(k) => k.clone(),
            Seg::Index(_) => "[]".to_owned(),
        }
    }
}

fn seg(s: &Segment) -> Option<Seg> {
    match s {
        Segment::Map { key } => Some(Seg::Key(key.clone())),
        Segment::Enum { variant } => Some(Seg::Variant(variant.clone())),
        Segment::Seq { index } => Some(Seg::Index(*index)),
        Segment::Unknown => None,
    }
}

/// The value at PATH of ROOT.
fn node<'a>(root: &'a mut Value, path: &[Seg]) -> Option<&'a mut Value> {
    let mut v = root;
    for s in path {
        // a variant that is only a name (a unit), or an internally tagged one (its payload is the object itself), has no
        // key to go into: the value itself is the place
        let into = match (&*v, s) {
            (Value::Object(m), Seg::Variant(k)) => m.contains_key(k),
            (_, Seg::Variant(_)) => false,
            _ => true,
        };
        if !into {
            continue;
        }
        v = match (v, s) {
            (Value::Object(m), Seg::Key(k) | Seg::Variant(k)) => m.get_mut(k)?,
            (Value::Array(a), Seg::Index(i)) => a.get_mut(*i)?,
            _ => return None,
        };
    }
    Some(v)
}

/// The place an error at PATH names: the value itself, or (when the value is an enum's payload that is not there yet) the
/// object that holds it.
enum Place<'a> {
    Value(&'a mut Value),
    Map(&'a mut Map<String, Value>, String),
}

fn node_or_parent<'a>(root: &'a mut Value, path: &[Seg]) -> Option<Place<'a>> {
    let (last, parent) = path.split_last()?;
    let holder = node(root, parent)?;
    match (holder, last) {
        (Value::Object(m), Seg::Key(k)) => Some(Place::Map(m, k.clone())),
        (Value::Array(a), Seg::Index(i)) => a.get_mut(*i).map(Place::Value),
        (Value::Object(m), Seg::Variant(k)) => Some(Place::Map(m, k.clone())),
        _ => None,
    }
}

/// The size in "invalid length 1, expected a tuple of size 2" (or "... with 2 elements", "... an array of length 2").
fn short_length(msg: &str) -> Option<usize> {
    let rest = msg.strip_prefix("invalid length ")?;
    let wanted = &rest[rest.find(", expected")?..];
    let digits: String = wanted
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// The name in "missing field `name`".
fn missing_field(msg: &str) -> Option<String> {
    let rest = msg.strip_prefix("missing field `")?;
    Some(rest[..rest.find('`')?].to_owned())
}

/// The variants that "unknown variant `x`, expected one of `A`, `B`" (or "expected `A`", "expected `A` or `B`") names, in
/// the order of the enum. Empty: the message is another one.
fn unknown_variants(msg: &str) -> Vec<String> {
    let Some(after) = msg.strip_prefix("unknown variant `") else {
        return Vec::new();
    };
    let Some(close) = after.find('`') else {
        return Vec::new();
    };
    // what is left, split at the backticks, has the names at the odd places
    after[close + 1..]
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn dotted(path: &[Seg]) -> String {
    dotted_text(&path.iter().map(Seg::text).collect::<Vec<_>>())
}

fn dotted_text(parts: &[String]) -> String {
    let mut s = String::new();
    for p in parts {
        if p == "[]" {
            s.push_str("[]");
        } else {
            if !s.is_empty() {
                s.push('.');
            }
            s.push_str(p);
        }
    }
    s
}
