use glitnir::prim::Prim;
use glitnir::prim::Prim as P;

pub fn by_hand() -> Prim {
    Prim::Quad { id: 1 }
}

pub fn through_an_alias() -> P {
    P::Ring { id: 2 }
}

pub fn named_only(_p: &[Prim]) {}
