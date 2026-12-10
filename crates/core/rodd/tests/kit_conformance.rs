//! The kit's conformance test, the hub's half: each comp of `test/fixtures/kit/cases.json` expanded at each env by
//! `rodd::kit` equals `expected.json`'s entry. The Lisp half (`drgnx-ui-kit/conformance`) reads the same files,
//! so the hub and the Lisp chrome draw a component alike. `DRGNX_KIT_BLESS=1` writes `expected.json` instead.

use rodd::RowBuilder;
use rodd::kit::{self, Comp, KitEnv};
use serde_json::{Value, json};
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    // this crate is `crates/core/rodd`: the repository's root is three folders up
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.ancestors()
        .nth(3)
        .expect("the repository root")
        .join("test/fixtures/kit")
        .join(name)
}

fn read(b: &saman::Blocking, path: &std::path::Path) -> String {
    eitri::read_string(b, path, 64 << 20).unwrap()
}

/// Every case's expansion, as `expected.json` holds it: `[{name, text, runs, props, spaces}…]`.
fn expansions(b2: &saman::Blocking) -> Value {
    let cases: Value = serde_json::from_str(&read(b2, &fixture("cases.json"))).unwrap();
    let mut out = Vec::new();
    for e in cases["envs"].as_array().unwrap() {
        // an ASCII terminal's env sends the kit's glyphs in their ASCII form (`drgnx-view-env--kit-glyphs`)
        let ascii: Vec<(String, String)> = kit::GLYPHS
            .iter()
            .map(|(n, _, a)| ((*n).to_owned(), (*a).to_owned()))
            .collect();
        let is_ascii = e["ascii"].as_bool().unwrap();
        let density =
            serde_json::from_value(e.get("density").cloned().unwrap_or(json!("comfortable")))
                .unwrap();
        let env = KitEnv {
            density,
            scale: e["scale"].as_f64().unwrap() as f32,
            tty: e["tty"].as_bool().unwrap(),
            glyphs: if is_ascii { &ascii } else { &[] },
            ascii: is_ascii,
            icons: None,
        };
        for c in cases["comps"].as_array().unwrap() {
            let name = format!(
                "{}/{}",
                e["name"].as_str().unwrap(),
                c["name"].as_str().unwrap()
            );
            let comp: Comp = serde_json::from_value(c["comp"].clone()).unwrap();
            let mut b = RowBuilder::new(name.clone());
            kit::expand(&mut b, &env, &comp);
            let row = b.finish();
            let mut entry = json!({"name": name, "text": row.text, "runs": row.runs, "props": row.props, "spaces": row.spaces, "height": row.height});
            // a block component (a multi-line text input) is more than one row: the rows after the first, as the
            // Lisp half does not draw them (it draws the first row; the rest are the hub's)
            let rows = kit::expand_rows(&env, &name, &comp);
            assert_eq!(
                rows[0].text, row.text,
                "{name}: expand and expand_rows start alike"
            );
            if rows.len() > 1 {
                entry["more"] = rows[1..]
                    .iter()
                    .map(|r| json!({"text": r.text, "runs": r.runs, "props": r.props, "spaces": r.spaces, "height": r.height}))
                    .collect();
            }
            out.push(entry);
        }
    }
    Value::Array(out)
}

#[test]
fn kit_conformance() {
    saman::entry(|b| {
        let got = expansions(b);
        let path = fixture("expected.json");
        if std::env::var_os("DRGNX_KIT_BLESS").is_some() {
            let mut text = String::from("[\n");
            let items = got.as_array().unwrap();
            for (i, item) in items.iter().enumerate() {
                text.push_str(&serde_json::to_string(item).unwrap());
                text.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
            }
            text.push_str("]\n");
            eitri::replace_file(b, &path, text.as_bytes()).unwrap();
            return;
        }
        let want: Value = serde_json::from_str(&read(b, &path)).unwrap();
        let (got, want) = (got.as_array().unwrap(), want.as_array().unwrap());
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g, w, "{}", g["name"]);
        }
        assert_eq!(got.len(), want.len(), "the number of cases");
    })
    .unwrap();
}
