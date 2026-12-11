// an example named as the library: it needs `fixa`, which does not compile, so rustc never reaches its site
fn main() {
    let foo = fixa::count();
    assert_eq!(foo + fixb::total(), 1);
}
