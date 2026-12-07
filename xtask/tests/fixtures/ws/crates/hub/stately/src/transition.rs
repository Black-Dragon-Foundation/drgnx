// the bus's change: built only inside a `transition`
use straumr::Change;
// (another type called `Change` is not one: own_change.rs)

pub struct Owner;

impl Owner {
    pub async fn transition(&self) {
        let _made = Change { n: 1 };
    }
}

pub fn published() -> Change {
    Change { n: 2 }
}

pub fn transition(rx: Rx) {
    let _got = rx.recv();
    let _made = Change { n: 3 };
}
