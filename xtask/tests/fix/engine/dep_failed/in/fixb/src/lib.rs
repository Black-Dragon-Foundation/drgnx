// a site of the rule that rustc never reaches: this crate needs `fixa`, which does not compile
pub fn total() -> u32 {
    let foo = fixa::count();
    foo + 1
}
