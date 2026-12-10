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

bod::command! { id: "o", title: "O", doc: "", args: x, exposure: y, handler: z }
