//! The colours of the files whose language has a parser that is not ours (`colours/*`, docs/develop/packs.md). The
//! views keep the pieces ([`mynd::Highlighter::remote`]); this asks the hub for them, one question at a time for each
//! text, after a frame drew rows that have none. The editor never runs such a parser.
//!
//! A private file's text goes to no closed process: each question goes through [`App::ask_colours`], which asks the
//! hub's word on the file first and sends nothing else unless it says `normal`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use mynd::{HighlightOff, Piece, token_of};
use runstav::methods::colours::{
    ColourEdit, ColoursClose, ColoursOpen, ColoursOpened, ColoursRows, ColoursRowsAnswer, PART_MOST,
};
use runstav::methods::files::Privacy;
use serde_json::{Value, json};
use skald::paint::Colour;
use skra::DocId;
use vefr::{Moved, Rope};

use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::Msg;

/// The words of a question that the hub did not answer.
const NO_ANSWER: &str = "Colours stopped: the hub gave no answer. Run \"Try colours again\".";

/// What the hub said to one question.
enum Said {
    /// The hub did not say that the file is normal: nothing was sent.
    Private,
    /// The hub said that the file is normal, and nothing else was asked.
    Normal,
    Part(ColoursOpened),
    Rows(ColoursRowsAnswer),
}

/// The question that is on its way.
struct Flight {
    got: mpsc::Receiver<villa::Result<Said>>,
    asked: Asked,
}

enum Asked {
    /// Is the file still normal.
    Word,
    /// A part of the text, which ends at this byte.
    Part(usize),
    Rows {
        version: u64,
        rope: Rope,
        want: Vec<[u32; 2]>,
    },
}

/// The text that goes to the hub in parts.
struct Sending {
    version: u64,
    rope: Rope,
    at: usize,
}

/// What the editor knows of one text at the hub.
struct File {
    /// The number by which the hub knows it, of this connection.
    number: u64,
    path: PathBuf,
    hash: String,
    /// The whole text that the hub has.
    sent: Option<(u64, Rope)>,
    sending: Option<Sending>,
    flight: Option<Flight>,
    /// Why it has no colours.
    off: Option<HighlightOff>,
}

#[derive(Default)]
pub(crate) struct ClosedColours {
    files: BTreeMap<DocId, File>,
    next: u64,
    connection: Option<u64>,
    /// What makes a file private may have changed: the hub is asked about each file that it has.
    recheck: bool,
}

impl ClosedColours {
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// What makes a file private may have changed.
    pub(crate) fn recheck(&mut self) {
        self.recheck = true;
    }
}

/// The one edit that makes OLD into NEW, when EDITS did (oldest first): the hull of all of them.
fn hull(old: &Rope, new: &Rope, edits: &[Moved]) -> Option<Vec<ColourEdit>> {
    let mut hull: Option<(usize, usize, usize)> = None;
    for m in edits {
        let Some((lo, mut old_end, mut new_end)) = hull else {
            hull = Some((m.at, m.at + m.del, m.at + m.ins));
            continue;
        };
        if m.at + m.del > new_end {
            old_end += m.at + m.del - new_end;
            new_end = m.at + m.del;
        }
        hull = Some((lo.min(m.at), old_end, new_end - m.del + m.ins));
    }
    let Some((lo, old_end, new_end)) = hull else {
        return Some(Vec::new());
    };
    let at = old.offset_of_char(lo);
    let del = old.offset_of_char(old_end) - at;
    let ins = new
        .bytes_in(new.offset_of_char(lo)..new.offset_of_char(new_end))
        .ok()?;
    Some(vec![ColourEdit {
        at: at as u64,
        del: del as u64,
        ins: String::from_utf8(ins).ok()?,
    }])
}

fn pieces(spans: &[[u32; 3]]) -> Vec<Piece> {
    spans
        .iter()
        .filter_map(|[start, len, colour]| {
            Some(Piece {
                start: *start,
                len: *len,
                token: token_of(Colour::of_number(*colour)?),
            })
        })
        .collect()
}

impl App {
    /// THE way to the hub for the colours of the file PATH: its word is asked first, and METHOD with PARAMS goes only
    /// when the file is normal; with none, the word is all that is asked. None when the hub is away.
    fn ask_colours(
        &mut self,
        path: &Path,
        call: Option<(&'static str, Value)>,
        read: fn(Value) -> villa::Result<Said>,
    ) -> Option<mpsc::Receiver<villa::Result<Said>>> {
        let link = self.link.as_ref().filter(|l| l.connection().is_some())?;
        let (tx, got) = mpsc::channel();
        let link = link.clone();
        let pool = link.pool().clone();
        let path = path.to_path_buf();
        pool.spawn("app:colours", async move {
            let said = match crate::private::word_of(&link, path).await {
                Some(Privacy::Normal) => match call {
                    Some((method, params)) => link
                        .hub()
                        .call::<_, Value>(method, &params, DEADLINE)
                        .await
                        .and_then(read),
                    None => Ok(Said::Normal),
                },
                _ => Ok(Said::Private),
            };
            if tx.send(said).is_ok() {
                link.tell(Msg::Colours);
            }
        })
        .detach("a question about colours ends with the hub's answer");
        Some(got)
    }

    /// The hub lets go of the file NUMBER. No text goes with it.
    fn close_colours(&mut self, number: u64) {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            return;
        };
        let params = ColoursClose { file: number };
        let call = link
            .hub()
            .call::<_, serde_json::Value>("colours/close", &params, DEADLINE);
        link.pool()
            .clone()
            .spawn("app:colours", async move {
                if let Err(e) = call.await {
                    tracing::debug!("colours were not closed: {e}");
                }
            })
            .detach("the close of colours ends with the hub's answer");
    }

    /// Every file that a closed process gave no colours is tried again, with a new number.
    pub(crate) fn colours_again(&mut self) {
        let docs: Vec<DocId> = self
            .closed_colours
            .files
            .iter()
            .filter(|(_, f)| matches!(f.off, Some(HighlightOff::Closed { .. })))
            .map(|(doc, _)| *doc)
            .collect();
        for doc in docs {
            if let Some(file) = self.closed_colours.files.remove(&doc) {
                self.close_colours(file.number);
            }
            self.docs.documents().with_colours(doc, |h, _| {
                h.set_closed_off(None);
                if let Some(remote) = h.remote() {
                    remote.ask_again();
                }
            });
        }
    }

    /// Each turn: the answers that came go into the views, and a text that has rows with no colour is asked about.
    /// Whether something changed on the screen.
    pub(crate) fn colours_sync(&mut self) -> bool {
        let connection = self.link.as_ref().and_then(crate::link::Link::connection);
        let mut changed = false;
        if connection.is_some() && connection != self.closed_colours.connection {
            // a new connection: the hub has no text of ours; the pieces stay until the new ones come
            self.closed_colours.connection = connection;
            let old = std::mem::take(&mut self.closed_colours.files);
            for doc in old.into_keys() {
                self.docs.documents().with_colours(doc, |h, _| {
                    h.set_closed_off(None);
                    if let Some(remote) = h.remote() {
                        remote.ask_again();
                    }
                });
                changed = true;
            }
        }
        let drawn: BTreeSet<DocId> = self.docs.documents().closed_texts().into_iter().collect();
        let gone: Vec<DocId> = self
            .closed_colours
            .files
            .keys()
            .filter(|doc| !drawn.contains(doc))
            .copied()
            .collect();
        for doc in gone {
            if let Some(file) = self.closed_colours.files.remove(&doc) {
                self.close_colours(file.number);
            }
        }
        let recheck = std::mem::take(&mut self.closed_colours.recheck);
        for doc in drawn {
            changed |= self.colours_of(doc, recheck);
        }
        if changed {
            self.sync_chrome();
        }
        changed
    }

    /// One text: see [`App::colours_sync`].
    fn colours_of(&mut self, doc: DocId, recheck: bool) -> bool {
        let at = self.docs.documents().text_doc(doc, |d| d.binding.clone());
        // a text of no file has no word of the hub, so it goes nowhere
        let Ok(Some(path)) = at else {
            return false;
        };
        let Some(language) = self
            .docs
            .documents()
            .with_colours(doc, |h, _| h.language().to_owned())
        else {
            return false;
        };
        let Some(hash) = self.languages().hash_of(&language).map(str::to_owned) else {
            return false;
        };
        let held = self.closed_colours.files.get(&doc);
        // another name, or another version of the extension, is another file for the hub
        if held.is_none_or(|f| f.path != path || f.hash != hash) {
            let number = self.closed_colours.number();
            let fresh = File {
                number,
                path: path.clone(),
                hash: hash.clone(),
                sent: None,
                sending: None,
                flight: None,
                off: None,
            };
            if let Some(old) = self.closed_colours.files.insert(doc, fresh) {
                self.close_colours(old.number);
                self.docs
                    .documents()
                    .with_colours(doc, |h, _| h.set_closed_off(None));
            }
        }
        if self.is_private(&path) {
            return self.colours_private(doc);
        }
        let mut changed = self.colours_answer(doc);
        let Some(file) = self.closed_colours.files.get(&doc) else {
            return changed;
        };
        if file.flight.is_some() {
            return changed;
        }
        match file.off {
            // the hub may say now that it is normal again
            Some(HighlightOff::Private) if recheck => {
                if let Some(file) = self.closed_colours.files.get_mut(&doc) {
                    file.off = None;
                }
                self.docs.documents().with_colours(doc, |h, _| {
                    h.set_closed_off(None);
                    if let Some(remote) = h.remote() {
                        remote.ask_again();
                    }
                });
                return true;
            }
            Some(_) => return changed,
            None => {}
        }
        let wants = self
            .docs
            .documents()
            .with_colours(doc, |h, _| {
                h.off().is_none() && h.remote().is_some_and(|r| r.waits())
            })
            .unwrap_or(false);
        let Some(file) = self.closed_colours.files.get(&doc) else {
            return changed;
        };
        if file.sending.is_some() || (wants && file.sent.is_none()) {
            changed |= self.colours_part(doc);
        } else if wants {
            changed |= self.colours_rows(doc);
        } else if recheck && file.sent.is_some() {
            let got = self.ask_colours(&path, None, |_| Ok(Said::Normal));
            if let Some(file) = self.closed_colours.files.get_mut(&doc) {
                file.flight = got.map(|got| Flight {
                    got,
                    asked: Asked::Word,
                });
            }
        }
        changed
    }

    /// The file of DOC is private: the hub lets its text go, and no piece stays.
    fn colours_private(&mut self, doc: DocId) -> bool {
        let Some(file) = self.closed_colours.files.get_mut(&doc) else {
            return false;
        };
        if file.off == Some(HighlightOff::Private) {
            return false;
        }
        let had = file.sent.is_some() || file.sending.is_some() || file.flight.is_some();
        let number = file.number;
        file.sent = None;
        file.sending = None;
        file.flight = None;
        file.off = Some(HighlightOff::Private);
        if had {
            self.close_colours(number);
        }
        self.docs.documents().with_colours(doc, |h, _| {
            h.set_closed_off(Some(HighlightOff::Private));
            if let Some(remote) = h.remote() {
                remote.forget();
            }
        });
        true
    }

    /// The next part of the text of DOC.
    fn colours_part(&mut self, doc: DocId) -> bool {
        let Some(text) = self.docs.documents().with_colours(doc, |h, _| {
            h.remote().map(|r| {
                let (version, rope) = r.text();
                (version, rope.clone())
            })
        }) else {
            return false;
        };
        let language = self
            .docs
            .documents()
            .with_colours(doc, |h, _| h.language().to_owned())
            .unwrap_or_default();
        let Some(file) = self.closed_colours.files.get_mut(&doc) else {
            return false;
        };
        let sending = match (&mut file.sending, text) {
            (Some(s), _) => s,
            (none, Some((version, rope))) => none.insert(Sending {
                version,
                rope,
                at: 0,
            }),
            (None, None) => return false,
        };
        let len = sending.rope.len();
        let end = if sending.at + PART_MOST < len {
            sending.rope.clip(sending.at + PART_MOST)
        } else {
            len
        };
        let part = sending
            .rope
            .bytes_in(sending.at..end)
            .ok()
            .and_then(|b| String::from_utf8(b).ok());
        let Some(part) = part else {
            return false;
        };
        let params = ColoursOpen {
            file: file.number,
            language,
            hash: file.hash.clone(),
            version: sending.version,
            part,
            last: end == len,
        };
        let path = file.path.clone();
        let got = self.ask_colours(&path, Some(("colours/open", json!(params))), |v| {
            serde_json::from_value(v)
                .map(Said::Part)
                .map_err(|e| villa::Error::unavailable(e.to_string()))
        });
        if let Some(file) = self.closed_colours.files.get_mut(&doc) {
            file.flight = got.map(|got| Flight {
                got,
                asked: Asked::Part(end),
            });
        }
        false
    }

    /// The edits since the text that the hub has, and the rows that are wanted.
    fn colours_rows(&mut self, doc: DocId) -> bool {
        let Some(file) = self.closed_colours.files.get_mut(&doc) else {
            return false;
        };
        let Some((before, old)) = file.sent.clone() else {
            return false;
        };
        let (number, path) = (file.number, file.path.clone());
        let asked = self.docs.documents().with_colours(doc, |h, buf| {
            let remote = h.remote()?;
            let (version, rope) = remote.text();
            let rope = rope.clone();
            let edits = buf
                .edits_since(before)
                .ok()
                .and_then(|edits| hull(&old, &rope, &edits));
            Some(edits.map(|edits| (version, rope, edits, remote.take_want())))
        });
        match asked.flatten() {
            Some(Some((version, rope, edits, want))) => {
                let params = ColoursRows {
                    file: number,
                    before,
                    version,
                    edits,
                    want: want.clone(),
                };
                let got = self.ask_colours(&path, Some(("colours/rows", json!(params))), |v| {
                    serde_json::from_value(v)
                        .map(Said::Rows)
                        .map_err(|e| villa::Error::unavailable(e.to_string()))
                });
                if let Some(file) = self.closed_colours.files.get_mut(&doc) {
                    file.flight = got.map(|got| Flight {
                        got,
                        asked: Asked::Rows {
                            version,
                            rope,
                            want,
                        },
                    });
                }
                false
            }
            // the text does not remember what the hub has: it goes whole
            Some(None) => {
                if let Some(file) = self.closed_colours.files.get_mut(&doc) {
                    file.sent = None;
                }
                self.colours_part(doc)
            }
            None => false,
        }
    }

    /// Takes the answer for DOC, when it came.
    fn colours_answer(&mut self, doc: DocId) -> bool {
        let Some(file) = self.closed_colours.files.get_mut(&doc) else {
            return false;
        };
        let Some(flight) = &file.flight else {
            return false;
        };
        let said = match flight.got.try_recv() {
            Ok(said) => said,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                file.flight = None;
                return false;
            }
        };
        let Some(flight) = file.flight.take() else {
            return false;
        };
        match (said, flight.asked) {
            (Ok(Said::Private), _) => self.colours_private(doc),
            (Ok(Said::Normal), _) => false,
            (Ok(Said::Part(opened)), Asked::Part(end)) => {
                if let Some(why) = opened.off {
                    return self.colours_closed(doc, why);
                }
                if opened.text_again {
                    file.sending = None;
                } else if let Some(sending) = &mut file.sending {
                    sending.at = end;
                    if end == sending.rope.len() {
                        file.sent = file.sending.take().map(|s| (s.version, s.rope));
                    }
                }
                false
            }
            (
                Ok(Said::Rows(answer)),
                Asked::Rows {
                    version,
                    rope,
                    want,
                },
            ) => {
                if let Some(why) = answer.off {
                    return self.colours_closed(doc, why);
                }
                if answer.text_again {
                    file.sent = None;
                    self.docs.documents().with_colours(doc, |h, _| {
                        if let Some(remote) = h.remote() {
                            remote.ask_again();
                        }
                    });
                    return true;
                }
                file.sent = Some((version, rope.clone()));
                let rows: Vec<(u32, Vec<Piece>)> = answer
                    .rows
                    .iter()
                    .map(|r| (r.row, pieces(&r.spans)))
                    .collect();
                self.docs.documents().with_colours(doc, |h, buf| {
                    if let Some(remote) = h.remote() {
                        remote.apply(buf, version, &rope, &want, &rows);
                    }
                });
                true
            }
            (Ok(_), _) => false,
            (Err(e), _) => {
                tracing::debug!("colours: {e}");
                // one that lost its hub asks again at the next connection
                if self.link.as_ref().and_then(crate::link::Link::connection)
                    != self.closed_colours.connection
                {
                    return false;
                }
                self.colours_closed(doc, NO_ANSWER.to_owned())
            }
        }
    }

    fn colours_closed(&mut self, doc: DocId, why: String) -> bool {
        let off = HighlightOff::Closed { why };
        if let Some(file) = self.closed_colours.files.get_mut(&doc) {
            file.sent = None;
            file.sending = None;
            file.off = Some(off.clone());
        }
        self.docs
            .documents()
            .with_colours(doc, |h, _| h.set_closed_off(Some(off)));
        true
    }
}
