pub fn a_deadline_that_says_the_unit_is_down(unit: &str, deadline: I) -> Result<(), villa::Error> {
    loop {
        if answers() {
            return Ok(());
        }
        if clock::real_now() >= deadline {
            return Err(villa::Error::invalid(format!("{unit} is down")));
        }
        pause();
    }
}

pub fn a_deadline_that_says_the_process_stays(pid: u32, deadline: I) -> bool {
    while alive(pid) {
        if clock::real_now() >= deadline {
            return false;
        }
        pause();
    }
    true
}

pub fn a_deadline_that_says_nothing_is_there(rx: R, begun: I) -> Option<u8> {
    loop {
        if let Ok(v) = rx.try_recv() {
            return Some(v);
        }
        if begun.elapsed() > LIMIT {
            return None;
        }
    }
}

pub fn a_guard_that_gives_the_pid(state: S, deadline: I) -> Option<u32> {
    match state {
        S::Stopping(pid) if clock::real_now() >= deadline => return Some(pid),
        _ => None,
    }
}

pub fn a_deadline_that_gives_the_timeout(deadline: I) -> Result<(), villa::Error> {
    loop {
        if answers() {
            return Ok(());
        }
        if clock::real_now() >= deadline {
            return Err(villa::Error::timeout("Gave up waiting."));
        }
    }
}

pub fn a_deadline_that_passes_the_last_error_on(deadline: I) -> Result<(), E> {
    loop {
        match try_once() {
            Ok(v) => return Ok(v),
            Err(e) if clock::real_now() >= deadline => return Err(e),
            Err(_) => pause(),
        }
    }
}

pub fn a_deadline_that_returns_the_wait_type(deadline: I) -> Result<(), stund::Elapsed> {
    loop {
        if answers() {
            return Ok(());
        }
        if clock::real_now() >= deadline {
            return Err(stund::Elapsed);
        }
    }
}

pub fn a_clock_read_that_is_no_deadline(sent: I) -> bool {
    if sent.elapsed() > STDERR_EVERY {
        flush();
    }
    true
}
