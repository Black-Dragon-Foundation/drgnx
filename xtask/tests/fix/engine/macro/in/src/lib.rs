macro_rules! make {
    () => {
        pub fn made() {
            let foo = 1;
        }
    };
}

make!();

pub fn plain() {
    let foo = 2;
}
