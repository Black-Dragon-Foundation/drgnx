//! Hello params from arbitrary JSON, then the proof check against a fixed cap: as given, and with the right proof
//! for the client's nonce, on a main socket and on an agent socket.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ratatoskr::hello::{Session, Socket, hello};
use runstav::methods::hub::HelloParams;
use runstav::proof::{self, Cap};
use runstav::types::Hex64;
use std::hint::black_box;
use std::sync::OnceLock;

const HUB_NONCE: &str = "00112233445566778899aabbccddeeff";

/// The cap, made by the target's init before the first input.
static CAP: OnceLock<Cap> = OnceLock::new();

fn cap() -> &'static Cap {
    CAP.get().expect("the init made the cap")
}

/// A cap read from a file in a scratch folder of this run.
fn make_cap() -> Cap {
    let dir = std::env::temp_dir().join(format!("drgnx-fuzz-cap-{}", std::process::id()));
    saman::entry(|b| {
        eitri::fs::create_dir_all(b, &dir).unwrap();
        let file = dir.join("cap");
        eitri::fs::write(b, &file, "ab".repeat(32)).unwrap();
        let cap = Cap::read(b, &file).unwrap();
        // the folder is the run's own scratch: one that stays is no failure
        annall::done(eitri::fs::remove_dir_all(b, &dir), "remove the fuzz folder");
        cap
    })
    .unwrap()
}

fn session(socket: Socket) -> Session {
    let mut s = Session::new(1, socket);
    s.hub_nonce = HUB_NONCE.into();
    s
}

fuzz_target!(init: { annall::done(CAP.set(make_cap()).map_err(|_| "set twice"), "make the cap") }, |data: &[u8]| {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    let Ok((mut p, _ignored)) = runstav::decode::typed::<HelloParams>(&v) else {
        return;
    };
    let agent = || Socket::Agent {
        sid: "s1".into(),
        job: None,
    };
    for socket in [Socket::Main, agent()] {
        // a refusal is an answer: only a panic is a failure
        if let Err(refusal) = black_box(hello(&mut session(socket), cap(), &p, 0)) {
            black_box(refusal);
        }
    }
    let right = proof::client_proof(cap(), HUB_NONCE, p.nonce.as_str());
    p.proof = Hex64::new(right).ok();
    for socket in [Socket::Main, agent()] {
        let mut s = session(socket);
        if let Err(refusal) = black_box(hello(&mut s, cap(), &p, 7)) {
            black_box(refusal);
        }
        // a second hello on the same connection is refused, whatever it holds
        if let Err(refusal) = black_box(hello(&mut s, cap(), &p, 7)) {
            black_box(refusal);
        }
    }
});
