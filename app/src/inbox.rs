//! The UI thread's inbox: what the hub link's tasks post, and one descriptor that turns readable while something waits, so
//! the run loop's one wait (`saman::ui::wait_readable`) covers the hub as it covers the shell and the raster. A post never
//! waits: a full wake pipe already wakes the UI thread.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// The receiving end, on the UI thread.
pub struct Inbox<T> {
    rx: mpsc::Receiver<T>,
    wake: UnixStream,
}

/// The sending end, for any thread or task.
pub struct Post<T> {
    tx: mpsc::Sender<T>,
    kick: Arc<UnixStream>,
}

impl<T> Clone for Post<T> {
    fn clone(&self) -> Post<T> {
        Post {
            tx: self.tx.clone(),
            kick: Arc::clone(&self.kick),
        }
    }
}

/// A new inbox and its sending end.
pub fn inbox<T>() -> villa::Result<(Inbox<T>, Post<T>)> {
    let (wake, kick) = UnixStream::pair()
        .map_err(|e| villa::Error::io("The inbox's wake could not be made.").with_source(e))?;
    for end in [&wake, &kick] {
        end.set_nonblocking(true)
            .map_err(|e| villa::Error::io("The inbox's wake could not be made.").with_source(e))?;
    }
    let (tx, rx) = mpsc::channel();
    Ok((
        Inbox { rx, wake },
        Post {
            tx,
            kick: Arc::new(kick),
        },
    ))
}

impl<T> Inbox<T> {
    /// What was posted since the last call (never waits).
    pub fn take(&self) -> Vec<T> {
        let mut drain = [0u8; 64];
        while matches!((&self.wake).read(&mut drain), Ok(n) if n > 0) {}
        self.rx.try_iter().collect()
    }

    /// Turns readable while something is posted and not taken.
    pub fn wake_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    /// Wait until something is posted, at most BOUND, which is not zero; whether something is. [`Inbox::take`] is next. The
    /// run loop has no bound: it waits on [`Inbox::wake_fd`].
    pub fn wait(&self, _b: &saman::Blocking, bound: Duration) -> villa::Result<bool> {
        let lost = |e| villa::Error::io("The inbox's wait failed.").with_source(e);
        self.wake.set_nonblocking(false).map_err(lost)?;
        let got = self
            .wake
            .set_read_timeout(Some(bound))
            .and_then(|()| (&self.wake).read(&mut [0u8; 1]));
        self.wake.set_nonblocking(true).map_err(lost)?;
        match got {
            Ok(_) => Ok(true),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(false),
            // a signal ended the wait: the caller looks again
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(true),
            Err(e) => Err(lost(e)),
        }
    }
}

impl<T> Post<T> {
    /// T to the UI thread, which wakes. Nothing when the UI is gone.
    pub fn send(&self, t: T) {
        if self.tx.send(t).is_ok() {
            // a full pipe, or a UI thread that is gone, needs no second byte
            saman::delivered((&*self.kick).write(&[1]), "app: the inbox's wake");
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory and a socket pair).
    use super::*;

    #[test]
    fn a_post_wakes_the_descriptor_and_a_take_clears_it() {
        let (inbox, post) = inbox::<u32>().unwrap();
        assert!(inbox.take().is_empty());
        post.send(1);
        post.clone().send(2);
        // readable now: a read of the wake does not block
        let mut b = [0u8; 1];
        assert!((&inbox.wake).read(&mut b).is_ok());
        post.send(3);
        assert_eq!(inbox.take(), [1, 2, 3]);
        assert!(
            (&inbox.wake).read(&mut b).is_err(),
            "taken: nothing left to read"
        );
    }

    #[test]
    fn a_wait_ends_with_a_post_or_with_its_bound() {
        saman::entry(|b| {
            let (inbox, post) = inbox::<u32>().unwrap();
            assert!(!inbox.wait(b, Duration::from_millis(1)).unwrap());
            post.send(1);
            assert!(inbox.wait(b, Duration::from_secs(60)).unwrap());
            assert_eq!(inbox.take(), [1]);
            // the wake does not block after a wait
            assert!(inbox.take().is_empty());
        })
        .unwrap();
    }
}
