#[cfg(not(feature = "test-hooks"))]
fn shipped() {
    let foo = 1;
}

#[cfg(feature = "test-hooks")]
fn shipped() {}

fn main() {
    shipped();
}
