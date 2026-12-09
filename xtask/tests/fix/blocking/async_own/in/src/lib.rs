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

// a function of our own with no async form: its async caller runs it on the class of the helper it reaches
fn load(path: String) -> villa::Result<String> {
    Ok(eitri::fs::read_to_string(&path))
}

pub async fn serve(path: String) -> villa::Result<String> {
    let text = load(path)?;
    Ok(text)
}

// an error of its own that converts from `villa::Error`: the class call's error passes on too
pub struct AppError;

impl From<villa::Error> for AppError {
    fn from(_: villa::Error) -> Self {
        AppError
    }
}

fn open(path: String) -> Result<String, AppError> {
    Ok(eitri::fs::read_to_string(&path))
}

pub async fn app(path: String) -> Result<String, AppError> {
    let text = open(path)?;
    Ok(text)
}

// it takes the token but reaches no helper: no class can be chosen
fn quiet(_b: &saman::Blocking) -> villa::Result<u8> {
    Ok(1)
}

pub async fn ask() -> villa::Result<u8> {
    let n = quiet()?;
    Ok(n)
}
