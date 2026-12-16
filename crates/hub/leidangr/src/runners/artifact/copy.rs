//! The relay of one copy job (artifact placement spec §6.1, §6.3): the bytes of an artifact go from the source runner to
//! the hub and on to the target, in 1 MiB chunks over the runners' own session frames. The hub keeps no more than the
//! chunk in flight. Pure: frames in, [`Out`]s out; the queue sends the frames, writes the store and teaches the rates.
//!
//! 1. [`Relay::start`] asks the target what it has (`import-begin`); its answer (`import-part`) is the offset the source
//!    reads from (`export`), so a copy taken up again after a lost link sends only the rest.
//! 2. Each `export-chunk` at the expected offset goes on as an `import-chunk`; one at another offset is old and dropped.
//!    The store hears the offset ([`Out::Progress`]) at most once per [`PROGRESS_BYTES`] or [`PROGRESS_MS`].
//! 3. The target's `imported` ends the copy with the digest it computed (or why not); the copy's state checks it.
//! 4. Each hop that is a link teaches its rate in its own direction ([`Out::Sample`]); the hub's own machine is no hop.

use forseti::learn::Dir;
use sleipnir::proto::Frame;

use super::{CopyFailure, JobId, Variant};

/// The bytes of one chunk.
pub const CHUNK: usize = 1 << 20;
/// The store hears a copy's offset at most once per this many bytes...
pub const PROGRESS_BYTES: u64 = 16 << 20;
/// ...or this many milliseconds.
pub const PROGRESS_MS: u64 = 5_000;

/// The artifact a copy moves.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub project: String,
    pub key: String,
    pub variant: Variant,
    pub kind: String,
}

/// What the relay asks of the queue.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Send FRAME to runner TO.
    Send { to: String, frame: Box<Frame> },
    /// The copy is at OFFSET: the store's `CopyProgress`.
    Progress { offset: u64 },
    /// The link of MACHINE carried BYTES in DIR in SECS: `observe_transfer`.
    Sample {
        machine: String,
        dir: Dir,
        bytes: u64,
        secs: f64,
    },
    /// The copy job ends: the target's digest, or why not.
    End(Result<String, CopyFailure>),
}

/// One copy in flight.
#[derive(Clone, Debug)]
pub struct Relay {
    pub copy: JobId,
    pub from: String,
    pub to: String,
    pub item: Item,
    pub total: u64,
    pub digest: String,
    /// The offset the next chunk must have; none until the target said what it has.
    offset: Option<u64>,
    /// The current stream: the offset and the time its `export` went, the time of its last chunk.
    stream: (u64, u64, u64),
    /// The offset and the time the store last heard.
    told: (u64, u64),
    /// The copy was stopped: both ends were told, and the target's `imported` (or its lost link) ends it.
    stopped: bool,
}

impl Relay {
    /// Copy job COPY of ITEM (TOTAL bytes, content DIGEST) from runner FROM to runner TO, at NOW_MS: asks the target
    /// what it has.
    pub fn start(
        copy: &str,
        from: &str,
        to: &str,
        item: Item,
        total: u64,
        digest: &str,
        now_ms: u64,
    ) -> (Relay, Vec<Out>) {
        let r = Relay {
            copy: copy.into(),
            from: from.into(),
            to: to.into(),
            item,
            total,
            digest: digest.into(),
            offset: None,
            stream: (0, now_ms, now_ms),
            told: (0, now_ms),
            stopped: false,
        };
        let out = vec![r.begin()];
        (r, out)
    }

    /// The `import-begin` the target hears.
    fn begin(&self) -> Out {
        Out::Send {
            to: self.to.clone(),
            frame: Box::new(Frame::ImportBegin {
                copy: self.copy.clone(),
                project: self.item.project.clone(),
                key: self.item.key.clone(),
                variant: self.item.variant,
                kind: self.item.kind.clone(),
                total: self.total,
                digest: self.digest.clone(),
            }),
        }
    }

    /// The offset the next chunk must have.
    pub fn offset(&self) -> Option<u64> {
        self.offset
    }

    /// The rate samples of the current stream at its end, NOW_MS: each end that is a link, in its own direction.
    fn samples(&self, now_ms: u64) -> Vec<Out> {
        let (from_off, began, last_chunk) = self.stream;
        let bytes = self.offset.unwrap_or(from_off).saturating_sub(from_off);
        let mut out = vec![];
        for (machine, dir, until) in [
            (&self.from, Dir::FromRunner, last_chunk),
            (&self.to, Dir::ToRunner, now_ms),
        ] {
            let secs = until.saturating_sub(began) as f64 / 1000.0;
            if machine != forseti::place::inputs::HUB && bytes > 0 && secs > 0.0 {
                out.push(Out::Sample {
                    machine: machine.clone(),
                    dir,
                    bytes,
                    secs,
                });
            }
        }
        out
    }

    /// Frame F of runner MACHINE about this copy, at NOW_MS.
    pub fn on_frame(&mut self, machine: &str, f: &Frame, now_ms: u64) -> Vec<Out> {
        match f {
            Frame::ImportPart { copy, have } if *copy == self.copy && machine == self.to => {
                self.offset = Some(*have);
                self.stream = (*have, now_ms, now_ms);
                self.told = (*have, now_ms);
                vec![Out::Send {
                    to: self.from.clone(),
                    frame: Box::new(Frame::Export {
                        copy: self.copy.clone(),
                        project: self.item.project.clone(),
                        key: self.item.key.clone(),
                        variant: self.item.variant,
                        kind: self.item.kind.clone(),
                        offset: *have,
                    }),
                }]
            }
            Frame::ExportChunk {
                copy,
                offset,
                total,
                error,
                bytes,
                ..
            } if *copy == self.copy && machine == self.from => {
                if error.is_some() {
                    return vec![Out::End(Err(CopyFailure::SourceGone))];
                }
                if self.offset != Some(*offset) {
                    return vec![];
                }
                let next = offset + bytes.len() as u64;
                self.offset = Some(next);
                self.stream.2 = now_ms;
                let mut out = vec![Out::Send {
                    to: self.to.clone(),
                    frame: Box::new(Frame::ImportChunk {
                        copy: self.copy.clone(),
                        offset: *offset,
                        total: *total,
                        bytes: bytes.clone(),
                    }),
                }];
                let (at, when) = self.told;
                if next - at >= PROGRESS_BYTES || now_ms.saturating_sub(when) >= PROGRESS_MS {
                    self.told = (next, now_ms);
                    out.push(Out::Progress { offset: next });
                }
                out
            }
            // a runner found a live maker (a second copy of the key on its disk): not a gone source; the copy ends and
            // the copy waits in `busy` for that runner's `item-free` of the item the frame names
            Frame::CopyBusy { copy, item }
                if *copy == self.copy && (machine == self.to || machine == self.from) =>
            {
                vec![Out::End(Err(CopyFailure::Busy {
                    item: item.clone(),
                    runner: machine.to_string(),
                }))]
            }
            Frame::Imported {
                copy,
                digest,
                error,
            } if *copy == self.copy && machine == self.to => {
                let mut out = self.samples(now_ms);
                out.push(Out::End(match (digest, error) {
                    (Some(d), None) => Ok(d.clone()),
                    // the stop reached the target before the load: the answer is its cancel, not a failed load
                    (_, Some(_)) if self.stopped => Err(CopyFailure::Stopped),
                    (_, Some(e)) if e.contains("no room") || e.contains("disk full") => {
                        Err(CopyFailure::TargetDiskFull)
                    }
                    (_, Some(e)) => Err(CopyFailure::LoadFailed(e.clone())),
                    (None, None) => Err(CopyFailure::LoadFailed("no digest".into())),
                }));
                out
            }
            _ => vec![],
        }
    }

    /// Runner MACHINE's link was lost: a lost source ends the copy (the next plan finds another way); a lost target
    /// waits for its new link, unless the copy was stopped (no answer will come).
    pub fn lost(&mut self, machine: &str) -> Vec<Out> {
        if machine == self.to && self.stopped {
            return vec![Out::End(Err(CopyFailure::Stopped))];
        }
        if machine == self.from {
            return vec![Out::End(Err(CopyFailure::LinkLost))];
        }
        if machine == self.to {
            self.offset = None;
        }
        vec![]
    }

    /// Runner MACHINE has a new link at NOW_MS: a target is asked again what it has.
    pub fn relinked(&mut self, machine: &str, now_ms: u64) -> Vec<Out> {
        if machine != self.to {
            return vec![];
        }
        self.offset = None;
        self.stream = (0, now_ms, now_ms);
        vec![self.begin()]
    }

    /// The copy is stopped: both ends are told.
    pub fn stop(&mut self) -> Vec<Out> {
        self.offset = None;
        self.stopped = true;
        [&self.from, &self.to]
            .into_iter()
            .map(|m| Out::Send {
                to: m.clone(),
                frame: Box::new(Frame::CopyCancel {
                    copy: self.copy.clone(),
                }),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::place::inputs::HUB;

    fn item() -> Item {
        Item {
            project: "p".into(),
            key: "c".repeat(64),
            variant: Variant::Gate,
            kind: "command".into(),
        }
    }

    const TOTAL: u64 = 3 * CHUNK as u64;

    fn chunk(offset: u64) -> Frame {
        Frame::ExportChunk {
            copy: "cp".into(),
            offset,
            total: TOTAL,
            digest: "sha256:d".into(),
            error: None,
            bytes: vec![1; CHUNK],
        }
    }

    fn sends(out: &[Out]) -> Vec<(String, &Frame)> {
        out.iter()
            .filter_map(|o| match o {
                Out::Send { to, frame } => Some((to.clone(), &**frame)),
                _ => None,
            })
            .collect()
    }

    fn import_offsets(out: &[Out]) -> Vec<u64> {
        sends(out)
            .into_iter()
            .filter_map(|(_, f)| match f {
                Frame::ImportChunk { offset, .. } => Some(*offset),
                _ => None,
            })
            .collect()
    }

    // [D] pure (runners repair batch 11): a target that holds the artifact answers `import-begin` with `imported`; the
    // copy ends with that digest, the source is asked for nothing and no byte is relayed
    #[test]
    fn a_target_that_holds_the_artifact_ends_the_copy_without_asking_the_source() {
        let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        let out = r.on_frame(
            "t",
            &Frame::Imported {
                copy: "cp".into(),
                digest: Some("sha256:d".into()),
                error: None,
            },
            1,
        );
        assert!(sends(&out).is_empty(), "the source was asked: {out:?}");
        assert!(
            matches!(&out[..], [Out::End(Ok(d))] if d == "sha256:d"),
            "{out:?}"
        );
    }

    // [D] pure (spec §6.3 resume, Review Focus 1): the target's link is lost after one chunk; on its new link it is
    // asked again, its part (one chunk) is where the source reads from, and only the rest goes; the copy ends with the
    // target's digest, and a chunk the old stream still sends is dropped
    #[test]
    fn a_lost_link_mid_copy_resumes_from_the_targets_part() {
        let (mut r, out) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        assert!(
            matches!(&sends(&out)[..], [(to, Frame::ImportBegin { .. })] if to == "t"),
            "{out:?}"
        );
        let out = r.on_frame(
            "t",
            &Frame::ImportPart {
                copy: "cp".into(),
                have: 0,
            },
            1,
        );
        assert!(
            matches!(&sends(&out)[..], [(to, Frame::Export { offset: 0, .. })] if to == "s"),
            "{out:?}"
        );
        assert_eq!(import_offsets(&r.on_frame("s", &chunk(0), 2)), vec![0]);
        assert!(
            r.lost("t").iter().all(|o| !matches!(o, Out::End(_))),
            "a lost target ends nothing"
        );
        let again = r.relinked("t", 10);
        assert!(
            matches!(&sends(&again)[..], [(to, Frame::ImportBegin { .. })] if to == "t"),
            "{again:?}"
        );
        let one = CHUNK as u64;
        let out = r.on_frame(
            "t",
            &Frame::ImportPart {
                copy: "cp".into(),
                have: one,
            },
            11,
        );
        assert!(
            sends(&out)
                .iter()
                .any(|(to, f)| to == "s"
                    && matches!(f, Frame::Export { offset, .. } if *offset == one)),
            "{out:?}"
        );
        // a chunk at 0 again is the old stream's: dropped
        assert!(import_offsets(&r.on_frame("s", &chunk(0), 12)).is_empty());
        assert_eq!(import_offsets(&r.on_frame("s", &chunk(one), 13)), vec![one]);
        assert_eq!(
            import_offsets(&r.on_frame("s", &chunk(2 * one), 14)),
            vec![2 * one]
        );
        let end = r.on_frame(
            "t",
            &Frame::Imported {
                copy: "cp".into(),
                digest: Some("sha256:d".into()),
                error: None,
            },
            15,
        );
        assert!(end.contains(&Out::End(Ok("sha256:d".into()))), "{end:?}");
    }

    // [D] pure (spec §6.4): each link hop teaches its rate in its own direction: the source's link from the runner, the
    // target's to it; progress goes to the store at most once per 16 MiB
    #[test]
    fn copy_samples_teach_the_link_rate_in_each_direction() {
        let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        r.on_frame(
            "t",
            &Frame::ImportPart {
                copy: "cp".into(),
                have: 0,
            },
            0,
        );
        let mut all = vec![];
        for i in 0..3u64 {
            all.extend(r.on_frame("s", &chunk(i * CHUNK as u64), 1000 * (i + 1)));
        }
        all.extend(r.on_frame(
            "t",
            &Frame::Imported {
                copy: "cp".into(),
                digest: Some("sha256:d".into()),
                error: None,
            },
            4000,
        ));
        let samples: Vec<(String, Dir)> = all
            .iter()
            .filter_map(|o| match o {
                Out::Sample {
                    machine,
                    dir,
                    bytes,
                    secs,
                } => {
                    assert!(*bytes > 0 && *secs > 0.0, "{o:?}");
                    Some((machine.clone(), *dir))
                }
                _ => None,
            })
            .collect();
        assert!(
            samples.contains(&("s".into(), Dir::FromRunner)),
            "{samples:?}"
        );
        assert!(
            samples.contains(&("t".into(), Dir::ToRunner)),
            "{samples:?}"
        );
        assert!(
            samples
                .iter()
                .all(|(m, d)| (m == "s" && *d == Dir::FromRunner)
                    || (m == "t" && *d == Dir::ToRunner)),
            "{samples:?}"
        );
        let progress = all
            .iter()
            .filter(|o| matches!(o, Out::Progress { .. }))
            .count();
        assert!(progress <= 1, "3 MiB in 3 s: {all:?}");
    }

    // [D] pure (spec §6.1): when the hub's own machine is one end, that hop is no link: it teaches no rate, and the
    // frames still go to the runner (the in-process one included)
    #[test]
    fn a_copy_to_or_from_the_hubs_own_runner_is_one_hop() {
        for (from, to, remote, dir) in [
            (HUB, "t", "t", Dir::ToRunner),
            ("s", HUB, "s", Dir::FromRunner),
        ] {
            let (mut r, out) = Relay::start("cp", from, to, item(), TOTAL, "sha256:d", 0);
            assert!(
                matches!(&sends(&out)[..], [(t, Frame::ImportBegin { .. })] if t == to),
                "{out:?}"
            );
            let mut all = r.on_frame(
                to,
                &Frame::ImportPart {
                    copy: "cp".into(),
                    have: 0,
                },
                0,
            );
            for i in 0..3u64 {
                all.extend(r.on_frame(from, &chunk(i * CHUNK as u64), 1000 * (i + 1)));
            }
            all.extend(r.on_frame(
                to,
                &Frame::Imported {
                    copy: "cp".into(),
                    digest: Some("sha256:d".into()),
                    error: None,
                },
                4000,
            ));
            let samples: Vec<(String, Dir)> = all
                .iter()
                .filter_map(|o| match o {
                    Out::Sample { machine, dir, .. } => Some((machine.clone(), *dir)),
                    _ => None,
                })
                .collect();
            assert_eq!(samples, vec![(remote.to_string(), dir)], "{from} → {to}");
            assert!(all.contains(&Out::End(Ok("sha256:d".into()))));
        }
    }

    // [D] pure (spec §5.4): a stopped copy tells both ends (`copy-cancel`); a lost source ends the copy, the link lost
    #[test]
    fn a_stopped_copy_ends_stopping_then_gone() {
        let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        r.on_frame(
            "t",
            &Frame::ImportPart {
                copy: "cp".into(),
                have: 0,
            },
            0,
        );
        let mut told: Vec<String> = sends(&r.stop())
            .into_iter()
            .map(|(to, f)| {
                assert!(matches!(f, Frame::CopyCancel { .. }), "{f:?}");
                to
            })
            .collect();
        told.sort();
        assert_eq!(told, vec!["s".to_string(), "t".to_string()]);
        let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        assert_eq!(r.lost("s"), vec![Out::End(Err(CopyFailure::LinkLost))]);
    }

    // [D] pure (runner disk owners design, decision 3): a runner that finds a live maker of the same stream or copy ends
    // the copy with `copy-busy`: a typed end the next plan asks again for, never a gone source
    #[test]
    fn a_copy_busy_from_either_end_is_a_busy_end_never_a_gone_source() {
        for who in ["s", "t"] {
            let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
            let busy = Frame::CopyBusy {
                copy: "cp".into(),
                item: "import:gate:p:k".into(),
            };
            let out = r.on_frame("x", &busy, 1);
            assert!(out.is_empty(), "a stranger's frame ended the copy: {out:?}");
            let out = r.on_frame(who, &busy, 1);
            let want = CopyFailure::Busy {
                item: "import:gate:p:k".into(),
                runner: who.into(),
            };
            assert_eq!(out, vec![Out::End(Err(want))], "{who}");
        }
    }

    // [D] pure (W3 row try 3: a stopped copy ended nowhere): the target's `imported` with an error, after the stop,
    // ends the copy as stopped, not as a failed load
    #[test]
    fn a_stopped_copy_ends_on_the_targets_imported_as_stopped() {
        let (mut r, _) = Relay::start("cp", "s", "t", item(), TOTAL, "sha256:d", 0);
        r.stop();
        let out = r.on_frame(
            "t",
            &Frame::Imported {
                copy: "cp".into(),
                digest: None,
                error: Some("cancelled".into()),
            },
            1000,
        );
        assert!(
            out.contains(&Out::End(Err(CopyFailure::Stopped))),
            "{out:?}"
        );
    }
}
