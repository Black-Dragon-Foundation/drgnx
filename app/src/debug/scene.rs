//! The made-up answers of the pictures of the memory page, the machine code page and the object cards (a scene has no
//! hub).

use serde_json::{Value, json};

use super::code::{Place, What};
use crate::frame::App;

fn bad(e: serde_json::Error) -> villa::Error {
    villa::Error::internal(e.to_string())
}

impl App {
    /// The page WHAT (`memory`, `machine` or `objects`) in window OS, with the text of a made-up answer.
    pub(crate) fn debug_page_shown(&mut self, os: u64, what: &str) -> villa::Result<()> {
        let (kind, of) = match what {
            "memory" => (What::Memory, "masses"),
            "machine" => (What::Instructions, "orbit::solve"),
            _ => (What::Graph, "Locals"),
        };
        let place = Place {
            what: kind,
            session: "s1".to_owned(),
            reference: "0x7ffd0040".to_owned(),
            of: of.to_owned(),
            offset: 0,
        };
        self.open_code(os, place.clone())?;
        match kind {
            What::Memory => {
                let lines = (0..16)
                    .map(|i| {
                        let at = 0x7ffd_0040_u64 + i * 16;
                        format!("{at:#018x}  00 00 80 3f 00 00 00 40 00 00 40 40 00 00 80 40  ...?...@..@@...@")
                    })
                    .collect();
                self.code_told(&place, &Ok(lines));
            }
            What::Instructions => {
                let line = |at: u32, bytes: &str, text: &str| {
                    json!({
                        "address": format!("0x{at:x}"), "bytes": bytes, "instruction": text,
                        "symbol": "orbit::solve",
                    })
                };
                let code = json!([
                    line(0x401130, "55", "push rbp"),
                    line(0x401131, "48 89 e5", "mov rbp, rsp"),
                    line(0x401134, "48 83 ec 30", "sub rsp, 0x30"),
                    line(
                        0x401138,
                        "f2 0f 11 45 f8",
                        "movsd qword ptr [rbp - 0x8], xmm0"
                    ),
                    line(0x40113d, "e8 3e 00 00 00", "call 0x401180 <orbit::step>"),
                    line(0x401142, "c9", "leave"),
                    line(0x401143, "c3", "ret"),
                ]);
                let code = serde_json::from_value(code).map_err(bad)?;
                self.machine_told(&place, &Ok(code));
            }
            _ => {
                let got = serde_json::from_value(objects()).map_err(bad)?;
                self.graph_told(&place, &Ok(got));
            }
        }
        Ok(())
    }
}

/// A frame's locals with two objects, one that changed and one new.
fn objects() -> Value {
    let field =
        |name: &str, value: &str, to: Option<&str>| json!({"name": name, "value": value, "to": to});
    let node = |id: &str, ty: &str, path: &str, fields: Vec<Value>| json!({"id": id, "type": ty, "path": path, "fields": fields});
    let card = |id: &str, col: u32, row: u32, height: u32| json!({"id": id, "col": col, "row": row, "width": 26, "height": height});
    json!({
        "graph": "g1", "session": "s1", "expr": "", "locals": true, "cut": 38,
        "nodes": [
            node("frame", "frame", "Locals", vec![
                field("body", "Body", Some("b")),
                field("step", "128", None),
                field("error", "0.0004", None),
            ]),
            node("b", "Body", "body", vec![
                field("mass", "5.97e24", None),
                field("radius", "6371", None),
                field("orbit", "Orbit", Some("o")),
            ]),
            node("o", "Orbit", "body.orbit", vec![
                field("period", "365.25", None),
                field("centre", "Body", Some("b")),
            ]),
        ],
        "cards": [card("frame", 3, 2, 4), card("b", 38, 2, 4), card("o", 73, 2, 3)],
        "edges": [
            {"from": "frame", "field": 0, "to": "b", "points": [[29, 3], [34, 3], [34, 2], [38, 2]]},
            {"from": "b", "field": 2, "to": "o", "points": [[64, 5], [69, 5], [69, 2], [73, 2]]},
        ],
        "cuts": [],
        "width": 102, "height": 12,
        "added": ["o"], "changed": ["b"], "gone": [],
    })
}
