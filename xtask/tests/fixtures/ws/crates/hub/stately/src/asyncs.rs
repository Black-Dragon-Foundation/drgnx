use std::fs;

pub async fn reads(rx: Rx) {
    let _text = fs::read_to_string("a");
    let _got = rx.recv();
}

pub async fn waits(rx: Rx) {
    let _got = rx.recv().await;
}

pub async fn offloaded() {
    let _job = || fs::read("a");
}

pub async fn handed_to_an_awaited_call(rx: Rx) {
    let _got = within(5, rx.recv()).await;
}
