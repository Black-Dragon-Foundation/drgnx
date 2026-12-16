//! Owns errors, paths, concurrency and data hygiene: their rules skip it.

pub fn home() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME")
}

pub const OWNER_HEX: &str = "#ff8800";

pub struct S;

impl mlua::UserData for S {}

pub fn raw(_k: skel::event::KeyEv) {}

pub fn owned_runtime(_b: &saman::Blocking) -> u8 {
    saman::block_on_current(async { 1 })
}

pub struct Ends;

impl Drop for Ends {
    fn drop(&mut self) {
        let _n = saman::entry(|_| 1);
    }
}

pub fn owned_lazy() -> &'static u8 {
    static S: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    S.get_or_init(|| urdr::open_readonly("a").unwrap())
}

bod::command! { id: "o", title: "O", doc: "", args: x, exposure: y, handler: z }

pub fn owned_flush(f: &std::fs::File) -> std::io::Result<()> {
    f.sync_all()
}
