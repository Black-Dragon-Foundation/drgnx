// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether the user asked the desktop for less motion.
//!
//! On Linux it is the portal's `org.freedesktop.portal.Settings`: `org.freedesktop.appearance` `reduced-motion`, or
//! `org.gnome.desktop.interface` `enable-animations` turned off. It runs where the caller runs it, never on the UI thread.
//! A desktop with no portal, and a system whose setting is not read yet, tell nothing.

/// Tells TELL whether the desktop asks for less motion: once when the portal answers, then at each change, until the
/// portal goes away.
#[cfg(target_os = "linux")]
pub async fn follow(tell: impl FnMut(bool)) {
    let done = match zbus::Connection::session().await {
        Ok(conn) => portal::follow(&conn, tell).await,
        Err(e) => Err(e),
    };
    if let Err(e) = done {
        tracing::debug!("the desktop's ask for less motion is not read: {e}");
    }
}

/// Not read on this system yet.
#[cfg(not(target_os = "linux"))]
pub async fn follow(_tell: impl FnMut(bool)) {}

#[cfg(target_os = "linux")]
pub mod portal {
    //! The portal's calls, on a connection the caller gives (a test gives one to a mock portal).

    use std::collections::HashMap;
    use std::future::poll_fn;
    use std::pin::pin;

    use zbus::OwnedVariant;
    use zbus::export::futures_core::Stream;

    const BUS: &str = "org.freedesktop.portal.Desktop";
    const OBJECT: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    const APPEARANCE: &str = "org.freedesktop.appearance";
    const GNOME: &str = "org.gnome.desktop.interface";

    /// What the desktop's two settings say.
    #[derive(Default)]
    struct Said {
        reduced: bool,
        still: bool,
    }

    impl Said {
        fn take(&mut self, namespace: &str, key: &str, value: &OwnedVariant) {
            let Ok(value) = value.try_clone() else {
                return;
            };
            match (namespace, key) {
                (APPEARANCE, "reduced-motion") => {
                    self.reduced = u32::try_from(value).is_ok_and(|v| v == 1);
                }
                (GNOME, "enable-animations") => {
                    self.still = bool::try_from(value).is_ok_and(|on| !on);
                }
                _ => {}
            }
        }

        fn less(&self) -> bool {
            self.reduced || self.still
        }
    }

    /// [`super::follow`] on CONN.
    pub async fn follow(conn: &zbus::Connection, mut tell: impl FnMut(bool)) -> zbus::Result<()> {
        let settings = zbus::Proxy::new(conn, BUS, OBJECT, SETTINGS).await?;
        // followed before the read, so that no change between them is lost
        let mut changes = settings.receive_signal("SettingChanged").await?;
        let all: HashMap<String, HashMap<String, OwnedVariant>> = settings
            .call("ReadAll", &(vec![APPEARANCE, GNOME],))
            .await?;
        let mut said = Said::default();
        for (namespace, keys) in &all {
            for (key, value) in keys {
                said.take(namespace, key, value);
            }
        }
        let mut less = said.less();
        tell(less);
        while let Some(m) = poll_fn(|cx| pin!(&mut changes).poll_next(cx)).await {
            let (namespace, key, value): (String, String, OwnedVariant) = m.body().deserialize()?;
            said.take(&namespace, &key, &value);
            if said.less() != less {
                less = said.less();
                tell(less);
            }
        }
        Ok(())
    }
}
