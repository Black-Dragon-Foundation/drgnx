mod saman {
    pub struct Blocking;

    pub fn entry<T>(f: impl FnOnce(&Blocking) -> T) -> Result<T, String> {
        Ok(f(&Blocking))
    }
}

mod eitri {
    /// It took the token once; a read of /proc waits on no disk, so it gave the token up.
    pub fn read_under(path: &str) -> String {
        path.to_string()
    }

    pub mod fs {
        pub fn read_to_string(_b: &crate::saman::Blocking, path: &str) -> String {
            path.to_string()
        }
    }
}

fn proc_text(b: &saman::Blocking, name: &str) -> String {
    eitri::read_under(b, name)
}

fn pid_of(b: &saman::Blocking, name: &str) -> String {
    proc_text(b, name)
}

pub struct Peer;

impl Peer {
    pub fn status(&self, b: &saman::Blocking) -> String {
        format!("{}", pid_of(b, "peer"))
    }
}

fn multi(
    b: &saman::Blocking,
    first_name_of_the_peer_to_read: &str,
    second_name_of_the_peer_to_read: &str,
) -> String {
    proc_text(b, first_name_of_the_peer_to_read) + second_name_of_the_peer_to_read
}

fn keeps(b: &saman::Blocking, name: &str) -> String {
    eitri::fs::read_to_string(b, name) + &pid_of(b, name)
}

fn kept(_b: &saman::Blocking) -> u8 {
    1
}

pub fn main() {
    let text = saman::entry(|b| {
        let mut t = keeps(b, "a");
        t += &Peer.status(b);
        t += &multi(b, "c", "d");
        t += &kept(b).to_string();
        t
    });
    println!("{text:?}");
}
