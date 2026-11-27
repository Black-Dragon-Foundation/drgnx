//! The shell's timers as pure functions of elapsed monotonic time ([D]).

use super::*;

/// [D] The sidecar's heartbeat is lost 60 s after the last `BEAT` on its own clock, not before.
#[test]
fn beat_timeout_is_60_s_of_the_sidecars_clock() {
    assert_eq!(BEAT_LIMIT, Duration::from_secs(60));
    assert!(!beat_lost(Duration::ZERO, BEAT_LIMIT));
    assert!(!beat_lost(Duration::from_millis(59_999), BEAT_LIMIT));
    assert!(beat_lost(Duration::from_secs(60), BEAT_LIMIT));
    assert!(beat_lost(Duration::from_secs(3_600), BEAT_LIMIT));
}

/// [D] A write without progress for 60 s is a stall; any progress starts the count again.
#[test]
fn a_write_without_progress_for_60_s_is_a_stall() {
    assert_eq!(STALL, Duration::from_secs(60));
    assert!(!stalled(Duration::from_millis(59_999), STALL));
    assert!(stalled(Duration::from_secs(60), STALL));
    // an injected limit, as the tests of both ends use
    assert!(stalled(
        Duration::from_millis(300),
        Duration::from_millis(300)
    ));
    assert!(!stalled(
        Duration::from_millis(299),
        Duration::from_millis(300)
    ));
}

/// An output whose reader has gone: every write is `EPIPE`.
struct Gone;

impl AsyncWrite for Gone {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// [D] The peer closing the channel is its end whichever way this end learns of it: the reader's end of file, or the
/// writer's broken pipe when it had a frame to write as the peer's side closed.  Which comes first is a race, so both
/// are `Eof`; any other failed write stays an `Io`.
#[test]
fn a_broken_pipe_on_the_channel_is_its_peer_closing_not_an_io_failure() {
    saman::Executor::new(1).unwrap().block_on(async {
        let shell: Shell<tokio::io::DuplexStream> =
            Shell::new(Config::new(Side::Sidecar), Log::default());
        // an input that stays open: only the writer can end the channel
        let (held, input) = tokio::io::duplex(64);
        shell.send(Frame::empty(0, Kind::Beat));
        assert_eq!(shell.run(input, Gone).await, End::Eof);
        drop(held);
    })
}
