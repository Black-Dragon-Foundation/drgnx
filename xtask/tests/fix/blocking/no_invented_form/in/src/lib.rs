mod villa {
    pub struct Error;

    pub type Result<T> = std::result::Result<T, Error>;
}

mod saman {
    pub struct Blocking;
}

// a free function whose name is `open` with `_async`: it is not the async form of the method `App::open`
pub mod files {
    pub async fn open_async(_path: &str) {}
}

pub struct App;

impl App {
    // no async form beside it, and it reaches no helper: the call is reported
    pub fn open(&self, _b: &saman::Blocking, _path: &str) -> villa::Result<u8> {
        Ok(1)
    }

    // its async form is beside it: the call becomes that form, awaited
    pub fn save(&self, _b: &saman::Blocking, _path: &str) {}

    pub async fn save_async(&self, _path: &str) {}
}

pub async fn run(app: &App) -> villa::Result<u8> {
    app.save("p");
    let n = app.open("p")?;
    Ok(n)
}
