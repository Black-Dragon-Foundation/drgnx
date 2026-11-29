pub fn init() {
    tracing_subscriber::fmt().init();
}

pub fn global(s: impl tracing::Subscriber + Send + Sync + 'static) {
    tracing::subscriber::set_global_default(s).unwrap();
}

pub fn scoped(s: impl tracing::Subscriber + Send + Sync + 'static) {
    // a scope is not an installation
    let _guard = tracing::subscriber::set_default(s);
}
