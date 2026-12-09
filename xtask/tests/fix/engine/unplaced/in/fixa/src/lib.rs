pub fn helper() {}

pub fn one() {
    let foo = 1;
}

pub fn two() {
    // the rename of this one also renames `helper`
    let foo = 2;
}
