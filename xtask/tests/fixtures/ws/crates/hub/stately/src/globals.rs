use std::cell::RefCell;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, OnceLock, RwLock};

pub static COUNT: AtomicU64 = AtomicU64::new(0);
pub static LOCKED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
pub static SHARED: OnceLock<RwLock<u8>> = OnceLock::new();
pub static ONCE: OnceLock<String> = OnceLock::new();

thread_local! {
    static CELL: RefCell<u8> = RefCell::new(0);
}

pub fn leak() -> &'static str {
    Box::leak(String::new().into_boxed_str())
}

pub fn leak_method() -> &'static [u8] {
    Vec::<u8>::new().leak()
}

/// A process-wide lock around `()` still couples unrelated callers through a global: in product code the fence is its
/// owner's field.
pub static FENCE: RwLock<()> = RwLock::new(());

/// A static of a test build is test code.
#[cfg(test)]
static TEST_ONLY: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// A fence of test code (tests that take turns on a process-wide resource) is test code too.
#[cfg(test)]
static TEST_FENCE: Mutex<()> = Mutex::new(());
