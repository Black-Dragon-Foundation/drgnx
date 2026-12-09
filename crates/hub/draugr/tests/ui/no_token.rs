//! A blocking helper called with no `&saman::Blocking` token does not compile: an async caller awaits the async form.

fn main() {
    let spec = draugr::Spec {
        program: "/bin/true".into(),
        args: Vec::new(),
        env: Vec::new(),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    std::hint::black_box(draugr::run(spec, std::time::Duration::from_secs(1)));
}
