use std::time::Duration;

const TICK: Duration = Duration::from_millis(100);

pub fn in_select() {
    loop {
        select! {
            _ = rx.recv() => {}
            _ = sleep(TICK) => {}
        }
    }
}

pub fn in_select_handler() {
    loop {
        tokio::select! {
            _ = rx.recv() => { std::thread::sleep(TICK); }
        }
    }
}

pub fn parked() {
    loop {
        std::thread::park_timeout(TICK);
    }
}

pub fn received(rx: Rx) {
    loop {
        let _ = rx.recv_timeout(TICK);
    }
}

pub fn waited(cv: Cv, g: G) {
    while true {
        let _ = cv.wait_timeout(g, TICK);
        let _ = cv.wait_timeout_while(g, TICK, |x| x);
    }
}

pub async fn timed(rx: Rx) {
    loop {
        let _ = clock::timeout(TICK, rx.recv()).await;
    }
}

pub async fn slept() {
    loop {
        sleep(TICK).await;
    }
}

pub fn reset(rx: Rx) {
    loop {
        let d = Deadline::after(Duration::from_secs(5));
        let e = Instant::now() + TICK;
        work(d, e);
    }
}

pub fn deadline_typed(rx: Rx) {
    loop {
        // timer: deadline — the job's time limit is set by the user; no event fires at it
        let _ = rx.recv_timeout(TICK);
    }
}

pub fn schedule_typed(rx: Rx) {
    loop {
        let _ = rx.recv_timeout(TICK); // timer: user-schedule — the user set this interval
    }
}

pub fn vanish_typed() {
    loop {
        select! {
            // timer: peer-may-vanish — a dead peer sends nothing
            // and the socket gives no notice
            _ = sleep(TICK) => {}
        }
    }
}

pub fn multi_line_typed(rx: Rx) {
    loop {
        // timer: deadline — the limit is a deadline
        let _ = rx
            .recv_timeout(TICK);
    }
}

pub fn unknown_class(rx: Rx) {
    loop {
        // timer: whenever — it is slow
        let _ = rx.recv_timeout(TICK);
    }
}

pub fn no_reason(rx: Rx) {
    loop {
        // timer: deadline
        let _ = rx.recv_timeout(TICK);
    }
}

pub fn other_comment(rx: Rx) {
    loop {
        // a timer is fine here
        let _ = rx.recv_timeout(TICK);
    }
}

pub fn outside_loop(rx: Rx) {
    let _ = rx.recv_timeout(TICK);
    let _ = Deadline::after(Duration::from_secs(5));
    let _ = timeout(TICK, work());
}

pub fn variable_deadline(rx: Rx, left: Duration) {
    loop {
        let _ = Deadline::after(left);
    }
}

pub fn constructor() {
    loop {
        let _ = villa::Error::timeout("gave up");
    }
}

pub async fn ticked() {
    let mut every = interval(TICK);
    loop {
        every.tick().await;
    }
}

pub async fn ticked_in_select(rx: Rx) {
    let mut every = clock::interval(TICK);
    loop {
        select! {
            _ = every.tick() => {}
            _ = rx.recv() => {}
        }
    }
}

pub async fn ticked_field(this: This) {
    loop {
        this.every.tick().await;
    }
}

pub async fn ticked_typed(this: This) {
    loop {
        // timer: user-schedule — the user set this interval
        this.every.tick().await;
    }
}

pub async fn ticked_once() {
    let mut every = interval(TICK);
    every.tick().await;
}

pub fn tick_of_a_model(map: Map) {
    loop {
        map.tick();
    }
}

pub async fn leased() {
    let mut lease = stund::Lease::new("a port that opens when it opens", TICK, TICK);
    loop {
        if lease.tick().await.is_err() {
            return;
        }
    }
}

pub async fn handler_tick(rx: Rx, beat: Beat) {
    loop {
        select! {
            _ = rx.recv() => beat.tick(),
        }
    }
}
