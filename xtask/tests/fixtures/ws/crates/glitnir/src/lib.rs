//! A drawing crate the app may not reach; the lists-views owner, which builds its own primitives.

pub fn quad() -> glitnir::prim::Prim {
    glitnir::prim::Prim::Quad { id: 1 }
}
