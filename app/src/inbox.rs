//! The UI thread's inbox: what the hub link's tasks post, and one descriptor that turns readable while something waits, so
//! the run loop's one wait (`saman::ui::wait_readable`) covers the hub as it covers the shell and the raster. A post never
//! waits: a full wake pipe already wakes the UI thread.

use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};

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
}
