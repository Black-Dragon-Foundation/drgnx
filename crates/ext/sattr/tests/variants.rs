//! Variants and resources together, generated from a test world (tests/wit-variants: the real `ui` interface uses the
//! same shapes). The Luau host runs them; the component host's bindings are compiled against wasmtime's `bindgen!` of
//! the same WIT, which proves the conversions both ways. A variant is a table `{ kind = "case", value = payload }` in Luau.
//! test-pattern: generate a world, run Luau scripts over a fake editor, read what the fake saw and what the script got.

use std::sync::{Arc, Mutex, RwLock};

mod b {
    wasmtime::component::bindgen!({
        path: "tests/wit-variants",
        world: "w",
        imports: { default: trappable },
    });
}

#[allow(dead_code)]
mod g {
    include!(concat!(env!("OUT_DIR"), "/var_gen.rs"));
}

use g::acme_var_v1_0_0::v::{Oops, Point, Shape};

#[derive(Clone, Debug)]
pub struct C;

pub struct S<A> {
    pub api: g::WasmApi<A>,
}

#[derive(Default)]
struct Fake {
    next: u64,
    /// each board's puts
    boards: Vec<Vec<Shape>>,
    dropped: Vec<u64>,
}

impl g::acme_var_v1_0_0::v::Api for Fake {
    fn board_new(&mut self, _c: &C, _name: String) -> u64 {
        self.next += 1;
        self.boards.push(Vec::new());
        self.next
    }

    fn board_put(&mut self, _c: &C, rep: u64, s: Shape) -> Result<u32, Oops> {
        if s == Shape::Label("bad".to_string()) {
            return Err(Oops::Bad);
        }
        let b = &mut self.boards[rep as usize - 1];
        b.push(s);
        Ok(u32::try_from(b.len()).expect("a few"))
    }

    fn board_last(&mut self, _c: &C, rep: u64) -> Shape {
        self.boards[rep as usize - 1]
            .last()
            .cloned()
            .unwrap_or(Shape::Dot)
    }

    fn board_dropped(&mut self, _c: &C, rep: u64) {
        self.dropped.push(rep);
    }

    fn area(&mut self, _c: &C, s: Shape) -> f64 {
        match s {
            Shape::Dot | Shape::Label(_) => 0.0,
            Shape::Circle(r) => 3.0 * r * r,
            Shape::At(p) => p.x * p.y,
        }
    }
}

fn script() -> (mlua::Lua, Arc<Mutex<Fake>>) {
    let lua = mlua::Lua::new();
    let api = Arc::new(Mutex::new(Fake::default()));
    let caller = Arc::new(RwLock::new(C));
    let handles = Arc::new(Mutex::new(g::rt::HandleTable::new(16)));
    g::install_luau(&lua, &api, &caller, &handles, 16).expect("installs");
    (lua, api)
}

#[test]
fn mal_gen_binds_variants_and_resources() {
    let (lua, api) = script();
    // every case crosses: no payload, a scalar, a string, a record
    let kinds: String = lua
        .load(
            r#"
            local b = var.v.board.new("main")
            local n = b:put({ kind = "dot" })
            n = b:put({ kind = "circle", value = 2.0 })
            local back_circle = b:last()
            b:put({ kind = "at", value = { x = 2.0, y = 5.0 } })
            local back_at = b:last()
            b:put({ kind = "label", value = "hi" })
            local back_label = b:last()
            return back_circle.kind .. ":" .. back_circle.value .. " " .. back_at.kind .. ":" .. back_at.value.x
                .. "," .. back_at.value.y .. " " .. back_label.kind .. ":" .. back_label.value .. " " .. n
            "#,
        )
        .eval()
        .expect("the script runs");
    assert_eq!(kinds, "circle:2 at:2,5 label:hi 2");
    assert_eq!(
        saman::lock(&api).boards[0],
        vec![
            Shape::Dot,
            Shape::Circle(2.0),
            Shape::At(Point { x: 2.0, y: 5.0 }),
            Shape::Label("hi".to_string())
        ]
    );
    // a variant as a plain function's parameter
    let area: f64 = lua
        .load(r#"return var.v.area({ kind = "circle", value = 2.0 })"#)
        .eval()
        .expect("area");
    assert_eq!(area, 12.0);
    // an API failure is returned, never raised
    let failed: String = lua
        .load(
            r#"
            local b = var.v.board.new("x")
            local ok, e = b:put({ kind = "label", value = "bad" })
            return tostring(ok) .. " " .. tostring(e)
            "#,
        )
        .eval()
        .expect("the script runs");
    // the error type is an enum: its case is the second value
    assert_eq!(failed, "nil bad");
    // a case the variant does not have, and a payload of the wrong kind, are raised and name the field
    for src in [
        r#"var.v.board.new("x"):put({ kind = "cube" })"#,
        r#"var.v.board.new("x"):put({ kind = "circle", value = "wide" })"#,
        r#"var.v.board.new("x"):put({ value = 1.0 })"#,
    ] {
        let e = lua.load(src).exec().expect_err(src).to_string();
        // the message names the case or the field that was wrong
        assert!(
            e.contains("kind") || e.contains("value") || e.contains(".circle"),
            "{src}: {e}"
        );
    }
}
