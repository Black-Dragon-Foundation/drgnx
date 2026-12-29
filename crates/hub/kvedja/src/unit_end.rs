//! The end of a systemd user unit, as an event: the user manager says `UnitRemoved` when it has taken a
//! unit away, and only then is the unit's name free for a new `systemd-run --unit`. The signal is asked for before the
//! look that the wait follows, so an end that comes between that look and the wait is kept.
//!
//! Nothing here stops, signals or starts a unit: the name can already be the unit of a hub that another client started.

use jord::linux::jobwait::Ringer;
use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zbus::address::Address;
use zbus::address::transport::{Transport, Unix, UnixSocket};
use zbus::connection::Builder;
use zbus::export::futures_core::Stream;
use zbus::{MatchRule, MessageStream};

const BUS: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "/org/freedesktop/systemd1";
const INTERFACE: &str = "org.freedesktop.systemd1.Manager";

/// How long the user manager may take, at every door together, to say that it will tell of the unit's end.
const ASKED_WITHIN: Duration = Duration::from_secs(5);

/// What is kept of that time for each later door: a door there answers at once or not at all.
const LATER_DOOR: Duration = Duration::from_millis(500);

/// The time for a door with LATER doors after it, of the time LEFT: all but [`LATER_DOOR`] for each of them, as a busy
/// manager (a `daemon-reload`) can be slow at the first one. Where the time is short, no door has less than the others.
fn share(left: Duration, later: u32) -> Duration {
    left - LATER_DOOR.min(left / later.saturating_add(1)) * later
}

/// A way to the user manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Door {
    /// The user's bus in the runtime folder.
    Bus(PathBuf),
    /// The bus of `DBUS_SESSION_BUS_ADDRESS`.
    Session(String),
}

impl std::fmt::Display for Door {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Door::Bus(p) => write!(f, "{}", p.display()),
            Door::Session(_) => f.write_str("DBUS_SESSION_BUS_ADDRESS"),
        }
    }
}

/// The ways to the user manager: the user's bus in the runtime folder RUNTIME first, as the user's manager is there. SESSION
/// can name another bus, as in an old shell or under `dbus-run-session`; it is the only way where there is no runtime
/// folder.
///
/// The manager's own socket (`systemd/private` in RUNTIME, which `systemd-run --user` takes first) is no door: systemd calls
/// it internal, and zbus refuses its signals, whose sender is the name `org.freedesktop.systemd1` and not a unique name. So
/// `systemd-run` can work where no door answers.
pub fn doors(runtime: Option<PathBuf>, session: Option<String>) -> Vec<Door> {
    let bus = runtime
        .filter(|r| r.is_absolute())
        .map(|r| Door::Bus(r.join("bus")));
    let session = session.filter(|s| !s.is_empty()).map(Door::Session);
    bus.into_iter().chain(session).collect()
}

/// A connection through DOOR.
async fn open(door: Door) -> zbus::Result<zbus::Connection> {
    let address = match door {
        Door::Bus(p) => Address::from(Transport::Unix(Unix::new(UnixSocket::File(p)))),
        Door::Session(address) => address.as_str().try_into()?,
    };
    Builder::address(address).build().await
}

/// The thread and the runtime that hear the manager. Its drop never waits, so it may drop inside another runtime.
struct Pool(Option<saman::Executor>);

impl Drop for Pool {
    fn drop(&mut self) {
        if let Some(pool) = self.0.take() {
            pool.shutdown_background();
        }
    }
}

/// Heard until it drops: each time the user manager takes the unit away, the ringer rings.
pub struct UnitEnd {
    unit: String,
    /// The connection closed: no end is told any more.
    closed: Arc<AtomicBool>,
    _task: saman::Task<()>,
    _pool: Pool,
}

impl UnitEnd {
    /// The end of UNIT (its name without `.service`), told to RINGER; asked for within WITHIN at most. Err: the user manager
    /// answers at none of its [`doors`].
    pub fn hear(
        b: &saman::Blocking,
        unit: &str,
        ringer: Ringer,
        within: Duration,
    ) -> villa::Result<UnitEnd> {
        let doors = doors(
            stig::var_os(stig::SYSTEM_RUNTIME_VAR).map(PathBuf::from),
            stig::var("DBUS_SESSION_BUS_ADDRESS"),
        );
        UnitEnd::hear_at(b, doors, unit, ringer, within)
    }

    /// [`UnitEnd::hear`] at DOORS alone, the first of them that answers.
    pub fn hear_at(
        b: &saman::Blocking,
        doors: Vec<Door>,
        unit: &str,
        ringer: Ringer,
        within: Duration,
    ) -> villa::Result<UnitEnd> {
        let ways = doors
            .into_iter()
            .map(|d| (d.to_string(), open(d)))
            .collect();
        UnitEnd::first(b, ways, unit, ringer, within.min(ASKED_WITHIN))
    }

    /// [`UnitEnd::hear`] through the first of WAYS (its name, and the connection it makes) behind which a user manager
    /// answers. A bus with no user manager on it is none. Each way gets its [`share`] of the time that is left.
    fn first<F: Future<Output = zbus::Result<zbus::Connection>>>(
        _b: &saman::Blocking,
        ways: Vec<(String, F)>,
        unit: &str,
        ringer: Ringer,
        within: Duration,
    ) -> villa::Result<UnitEnd> {
        let pool = Pool(Some(saman::Executor::new(1)?));
        let Some(exec) = &pool.0 else {
            return Err(villa::Error::unavailable("no thread to hear systemd"));
        };
        let end = stund::real::instant() + within;
        let (conn, removed) = exec.drive(async {
            let mut failed = Vec::new();
            let mut later = u32::try_from(ways.len()).unwrap_or(u32::MAX);
            for (name, conn) in ways {
                later = later.saturating_sub(1);
                let left = end.saturating_duration_since(stund::real::instant());
                // timer: peer-may-vanish — a bus that is there and silent makes no event
                let asked = stund::real::timeout(share(left, later), async {
                    let conn = conn.await?;
                    let removed = removals(&conn, unit).await?;
                    zbus::Result::Ok((conn, removed))
                })
                .await;
                match asked {
                    Ok(Ok(got)) => return Ok(got),
                    Ok(Err(e)) => failed.push(format!("{name}: {e}")),
                    Err(_) => failed.push(format!("{name}: no answer in time")),
                }
            }
            let why = if failed.is_empty() {
                "there is no runtime folder and no session bus".to_owned()
            } else {
                failed.join("; ")
            };
            Err(villa::Error::unavailable(format!(
                "no user manager of systemd answers: {why}"
            )))
        })?;
        let closed = Arc::new(AtomicBool::new(false));
        let ended = closed.clone();
        let task = exec.spawn("unit-end", async move {
            // the connection lives as long as the signal is waited for
            let _conn = conn;
            let mut removed = pin!(removed);
            // an error is the end of the connection, and the stream's end follows it: no ring between the two
            while let Some(Ok(_)) = poll_fn(|cx| removed.as_mut().poll_next(cx)).await {
                ringer.ring();
            }
            // said before the ring: who wakes sees it
            ended.store(true, Ordering::SeqCst);
            ringer.ring();
        });
        Ok(UnitEnd {
            unit: unit.to_owned(),
            closed,
            _task: task,
            _pool: pool,
        })
    }

    /// Whether the end of UNIT is still heard here.
    pub fn hears(&self, unit: &str) -> bool {
        self.unit == unit && !self.closed.load(Ordering::SeqCst)
    }
}

/// The `UnitRemoved` signals of UNIT on CONN, asked for before the manager is asked to send its signals.
async fn removals(conn: &zbus::Connection, unit: &str) -> zbus::Result<MessageStream> {
    let name = format!("{unit}.service");
    // no sender: a signal that another program makes up costs one look
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path(MANAGER)
        .interface(INTERFACE)
        .member("UnitRemoved")
        .arg(0, name.as_str())
        .build()?
        .to_owned();
    let removed = MessageStream::for_match_rule(rule, conn, None).await?;
    // the manager sends its signals only while a client has asked for them; the answer also says that a manager is there
    conn.call_method(Some(BUS), MANAGER, Some(INTERFACE), "Subscribe", &())
        .await?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jord::linux::jobwait::Wait;
    use zbus::ObjectPath;
    use zbus::names::BusName;

    /// A user manager that notes who asked for its signals.
    struct Manager(Arc<AtomicBool>);

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Manager {
        fn subscribe(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Something that answers, and is no user manager.
    struct Other;

    #[zbus::interface(name = "org.example.Other")]
    impl Other {
        fn nothing(&self) {}
    }

    /// The two ends of a socket pair, the client's first: behind it a manager, or with none asked for another service.
    async fn pair(asked: Option<Arc<AtomicBool>>) -> (zbus::Connection, zbus::Connection) {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = zbus::connection::Builder::unix_stream(a)
            .server(zbus::Guid::generate())
            .p2p();
        let server = match asked {
            Some(asked) => server.serve_at(MANAGER, Manager(asked)),
            None => server.serve_at("/org/example", Other),
        }
        .build();
        let client = zbus::connection::Builder::unix_stream(b).p2p().build();
        let (server, client) = tokio::join!(server, client);
        (client.unwrap(), server.unwrap())
    }

    type Way = std::pin::Pin<Box<dyn Future<Output = zbus::Result<zbus::Connection>>>>;

    /// A way named NAME that gives CONN.
    fn way(name: &str, conn: zbus::Result<zbus::Connection>) -> (String, Way) {
        (name.to_owned(), Box::pin(async { conn }))
    }

    fn no_socket() -> zbus::Result<zbus::Connection> {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound).into())
    }

    const SOON: Duration = Duration::from_secs(10);

    async fn removed(server: &zbus::Connection, unit: &str) {
        let path = ObjectPath::try_from("/org/freedesktop/systemd1/unit/x").unwrap();
        server
            .emit_signal(
                None::<BusName<'_>>,
                MANAGER,
                INTERFACE,
                "UnitRemoved",
                &(unit, path),
            )
            .await
            .unwrap();
    }

    // [D] (a user manager on a socket pair): the manager is asked for its signals; the end of the unit wakes the wait; a
    // connection that closes wakes it too, and is then known not to hear
    #[test]
    fn the_units_end_and_the_end_of_the_connection_wake_the_wait() {
        saman::entry(|b| {
            let bus = saman::Executor::new(1).unwrap();
            let asked = Arc::new(AtomicBool::new(false));
            let (client, server) = bus.drive(pair(Some(asked.clone())));
            let wait = Wait::new(std::process::id()).unwrap();
            let ways = vec![way("manager", Ok(client))];
            let end = UnitEnd::first(b, ways, "drgnx-hub-1", wait.ringer(), SOON).unwrap();
            assert!(asked.load(Ordering::SeqCst), "the signals are asked for");
            assert!(end.hears("drgnx-hub-1") && !end.hears("drgnx-hub-2"));
            bus.drive(removed(&server, "drgnx-hub-1.service"));
            assert!(wait.until(b, SOON).changed);
            bus.drive(server.close()).unwrap();
            assert!(wait.until(b, SOON).changed);
            assert!(!end.hears("drgnx-hub-1"), "the connection is closed");
        })
        .unwrap();
    }

    // [D] (the same): the end of another unit comes first and that of ours second; the first signal heard is ours
    #[test]
    fn the_end_of_another_unit_is_not_heard() {
        saman::entry(|_| {
            let bus = saman::Executor::new(1).unwrap();
            bus.drive(async {
                let (client, server) = pair(Some(Arc::default())).await;
                let mut heard = removals(&client, "drgnx-hub-1").await.unwrap();
                removed(&server, "drgnx-hub-2.service").await;
                removed(&server, "drgnx-hub-1.service").await;
                let next = poll_fn(|cx| pin!(&mut heard).poll_next(cx)).await;
                let signal = next.unwrap().unwrap();
                let (unit, _): (String, zbus::OwnedObjectPath) =
                    signal.body().deserialize().unwrap();
                assert_eq!(unit, "drgnx-hub-1.service");
            });
        })
        .unwrap();
    }

    // [D] pure: the user's bus in the runtime folder is asked first, and the session's bus can be another one
    #[test]
    fn the_users_bus_is_the_first_door() {
        let run = || Some(PathBuf::from("/run/user/7"));
        let old = || Some("unix:path=/tmp/old".to_owned());
        let bus = Door::Bus("/run/user/7/bus".into());
        let session = Door::Session("unix:path=/tmp/old".into());
        assert_eq!(doors(run(), old()), [bus.clone(), session.clone()]);
        assert_eq!(doors(run(), None), [bus]);
        assert_eq!(doors(None, old()), [session]);
        assert!(doors(Some("".into()), Some(String::new())).is_empty());
    }

    // [D] pure: the first door has nearly all of the time, a door that failed at once leaves its time to the next one, and
    // a short time still reaches each door
    #[test]
    fn a_busy_manager_has_nearly_all_of_the_time() {
        let ms = Duration::from_millis;
        assert_eq!(share(ms(5000), 2), ms(4000));
        assert_eq!(share(ms(5000), 1), ms(4500));
        assert_eq!(share(ms(1000), 0), ms(1000));
        assert_eq!(share(ms(300), 2), ms(100));
        assert_eq!(share(Duration::ZERO, 2), Duration::ZERO);
    }

    // [D] (socket pairs): a socket that is not there, and a bus that answers with no user manager on it (a private one, or
    // one that an old shell names), are no end of the search: the manager behind the next door is heard
    #[test]
    fn a_dead_address_and_a_bus_with_no_manager_are_passed_over() {
        saman::entry(|b| {
            let bus = saman::Executor::new(1).unwrap();
            let (private, _private) = bus.drive(pair(None));
            let (client, server) = bus.drive(pair(Some(Arc::default())));
            let wait = Wait::new(std::process::id()).unwrap();
            let ways = vec![
                way("stale", no_socket()),
                way("private", Ok(private)),
                way("manager", Ok(client)),
            ];
            let _end = UnitEnd::first(b, ways, "drgnx-hub-1", wait.ringer(), SOON).unwrap();
            bus.drive(removed(&server, "drgnx-hub-1.service"));
            assert!(wait.until(b, SOON).changed);
        })
        .unwrap();
    }

    // [D]: where no door has a user manager, the error names each door
    #[test]
    fn no_manager_at_any_door_is_an_error_that_names_them() {
        saman::entry(|b| {
            let wait = Wait::new(std::process::id()).unwrap();
            let ways = vec![way("one", no_socket()), way("two", no_socket())];
            let e = UnitEnd::first(b, ways, "drgnx-hub-1", wait.ringer(), SOON)
                .err()
                .unwrap();
            assert_eq!(e.kind(), villa::Kind::Unavailable);
            assert!(
                e.message().contains("one: ") && e.message().contains("two: "),
                "{e}"
            );
        })
        .unwrap();
    }
}
