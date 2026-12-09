mod saman {
    pub struct Blocking;

    pub mod ui {
        // its closure gets no token, though the method is called `run`
        pub struct Watchdog;

        impl Watchdog {
            pub fn run<R>(&self, f: impl FnOnce() -> R) -> R {
                f()
            }
        }
    }
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

pub fn guarded(w: &saman::ui::Watchdog) -> String {
    w.run(|| eitri::fs::read_to_string("x"))
}
