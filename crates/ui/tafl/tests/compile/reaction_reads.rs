// A reaction gets only a write transaction: a read as a formula reads (recorded, inside a run) does not compile there.
fn main() {
    let pool = std::sync::Arc::new(saman::Executor::new(1).unwrap());
    let mut e = tafl::Engine::new(pool, std::sync::Arc::new(stund::Manual::default()));
    let s = e.slab(tafl::InstanceKey { doc: "d".into(), path: std::sync::Arc::from(&[][..]) });
    let a = e.state(s, 1u32);
    let b = e.state(s, 1u32);
    e.on_change(s, a, move |w: &mut tafl::Wr, v: u32| {
        let old = b.get(w);
        b.set(w, old + v);
    });
}
