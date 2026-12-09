mod saman {
    pub struct Blocking;

    pub mod blocking {
        pub struct Class;

        impl Class {
            pub async fn run<F, T>(&'static self, _task: &'static str, f: F) -> Result<T, String>
            where
                F: FnOnce(&super::Blocking) -> T + Send + 'static,
                T: Send + 'static,
            {
                Ok(f(&super::Blocking))
            }
        }

        pub static FS: Class = Class;
    }
}

mod eitri {
    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

// a function of our own with no async form: its async caller runs it on the class of the helper it reaches
fn load(path: String) -> Result<String, String> {
    Ok(eitri::fs::read_to_string(&path))
}

pub async fn serve(path: String) -> Result<String, String> {
    let text = load(path)?;
    Ok(text)
}

// it takes the token but reaches no helper: no class can be chosen
fn quiet(_b: &saman::Blocking) -> Result<u8, String> {
    Ok(1)
}

pub async fn ask() -> Result<u8, String> {
    let n = quiet()?;
    Ok(n)
}
