mod villa {
    pub struct Error;

    pub type Result<T> = std::result::Result<T, Error>;
}

mod saman {
    pub struct Blocking;

    pub mod blocking {
        pub struct Class;

        impl Class {
            pub async fn run<F, T>(
                &'static self,
                _task: &'static str,
                f: F,
            ) -> crate::villa::Result<T>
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

fn load(path: String) -> villa::Result<String> {
    Ok(eitri::fs::read_to_string(&path))
}

// the caller's error does not convert from `villa::Error`: reported
pub struct StoreError;

fn put(path: String) -> Result<String, StoreError> {
    Ok(eitri::fs::read_to_string(&path))
}

pub async fn store(path: String) -> Result<String, StoreError> {
    let text = put(path)?;
    Ok(text)
}

// the call would capture `ctx`, a borrow, in a closure that must be `'static`: reported
pub struct Ctx {
    pub path: String,
}

pub async fn peek(ctx: &Ctx) -> villa::Result<String> {
    let text = load(ctx.path.clone())?;
    Ok(text)
}

// in an async block the error type of `?` is not known: reported
pub fn later(path: String) -> impl std::future::Future<Output = villa::Result<String>> {
    async move {
        let text = load(path)?;
        Ok::<String, villa::Error>(text)
    }
}
