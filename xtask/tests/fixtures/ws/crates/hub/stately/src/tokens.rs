use rustix::fs;
use saman::Blocking;

pub fn makes(path: &str) {
    fs::mkdir(path, fs::Mode::RWXU).ok();
}

pub fn starts(cmd: &mut Cmd) {
    cmd.spawn();
}

pub fn in_a_closure(cmd: &mut Cmd) {
    let _job = || cmd.output();
}

pub fn takes(b: &Blocking, path: &str, cmd: &mut Cmd) {
    fs::mkdir(path, fs::Mode::RWXU).ok();
    cmd.spawn();
    let _job = || cmd.output();
}

pub fn gets_it_from_a_closure(cmd: &mut Cmd) {
    run(|b: &Blocking| cmd.spawn());
    run(|b| cmd.output());
}

pub fn spawns_with_arguments(pool: &Pool) {
    pool.spawn(task());
}

pub async fn awaits(cmd: &mut Cmd) {
    cmd.spawn().await;
    within(5, cmd.output()).await;
}

#[cfg(test)]
mod tests {
    fn a_test_needs_none(cmd: &mut Cmd) {
        cmd.spawn();
    }
}
