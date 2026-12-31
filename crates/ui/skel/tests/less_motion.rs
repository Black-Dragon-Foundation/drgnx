// SPDX-License-Identifier: GPL-3.0-or-later
//! The desktop's ask for less motion, read from a mock portal on a socket pair (never the user's session bus).
#![cfg(target_os = "linux")]

use std::collections::HashMap;

use skel::less_motion::portal;
use zbus::object_server::SignalEmitter;
use zbus::{OwnedVariant, Variant};

const OBJECT: &str = "/org/freedesktop/portal/desktop";
const GNOME: &str = "org.gnome.desktop.interface";

struct Mock;

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Mock {
    fn read_all(&self, _namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedVariant>> {
        let on = OwnedVariant::try_from(Variant::from(true)).expect("a plain value");
        let keys = HashMap::from([("enable-animations".to_owned(), on)]);
        HashMap::from([(GNOME.to_owned(), keys)])
    }

    #[zbus(signal)]
    async fn setting_changed(
        to: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()>;
}

#[test]
fn the_desktops_ask_for_less_motion_is_told_at_the_start_and_at_each_change() {
    let rt = saman::Executor::new(1).unwrap();
    rt.block_on(async {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = zbus::connection::Builder::unix_stream(a)
            .server(zbus::Guid::generate())
            .p2p()
            .serve_at(OBJECT, Mock)
            .build();
        let client = zbus::connection::Builder::unix_stream(b).p2p().build();
        let (server, client) = tokio::join!(server, client);
        let (server, client) = (server.unwrap(), client.unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let followed = portal::follow(&client, move |less| tx.send(less).unwrap());
        let changes = async {
            assert_eq!(rx.recv().await, Some(false), "animations are on");
            let at = server
                .object_server()
                .interface::<_, Mock>(OBJECT)
                .await
                .unwrap();
            for on in [false, true] {
                let value = Variant::from(on);
                Mock::setting_changed(at.signal_emitter(), GNOME, "enable-animations", value)
                    .await
                    .unwrap();
                assert_eq!(rx.recv().await, Some(!on));
            }
        };
        let bound = std::time::Duration::from_secs(10);
        stund::timeout(bound, async {
            tokio::select! {
                ended = followed => panic!("the follow ended: {ended:?}"),
                () = changes => {}
            }
        })
        .await
        .expect("the changes were told");
    });
}
