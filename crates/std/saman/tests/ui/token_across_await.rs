//! A future that holds the token across an `.await` is not `Send`: it cannot be spawned.

fn needs_send<F: std::future::Future + Send>(_f: F) {}

async fn hold(b: &saman::Blocking) {
    std::future::ready(()).await;
    std::hint::black_box(b);
}

fn main() {
    saman::entry(|b| needs_send(hold(b))).unwrap();
}
