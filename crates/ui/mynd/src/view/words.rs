//! A view of words ([`super::ViewBlock::words`]): what a person writes to somebody, not the lines of a file. It has the
//! letters of the interface, its lines break between two words, it is as high as its rows up to a limit, and it scrolls
//! by its rows.

use kvardi::{Lp, Scale};
use skuggsja::DisplayCfg;
use skuggsja::wrap::Words;
use stafr::{Fonts, Role};
use tafl::{Engine, Obj};

use super::{Gutter, Pane, Source, Texts, ViewModel, rows};
use crate::block::Kind;
use crate::host::Documents;

/// How high a line of words is, logical px.
pub(crate) const LINE: f32 = 20.0;

impl Pane {
    /// The row at the top of the view, when it is a view of words.
    pub(super) fn words_top(&self) -> Option<u64> {
        self.cfg?.words.map(|_| self.down)
    }
}

impl Texts {
    /// What the rows of a view of words WIDTH wide are made for.
    pub(super) fn words_cfg(
        &mut self,
        b: &saman::Blocking,
        (fonts, scale): (&Fonts, &Scale),
        width: f32,
    ) -> DisplayCfg {
        let eff = scale.effective();
        let wide = |text: &str| stafr::advance(b, fonts, Role::Ui, text, None, scale) / eff;
        let at = (eff.to_bits(), fonts.generation());
        let words = match self.letters {
            Some((for_what, words)) if for_what == at => words,
            _ => {
                let mut ascii = [0.0; 95];
                for (c, w) in (b' '..).zip(&mut ascii) {
                    *w = wide(char::from(c).encode_utf8(&mut [0; 4]));
                }
                // the widest letter: a row of other letters breaks too soon, and never too late
                let other = wide("W");
                let words = Words { ascii, other };
                self.letters = Some((at, words));
                words
            }
        };
        DisplayCfg {
            tab_width: rows::TAB,
            // the sum of the letters is not to the px what the shaped row is
            width: Lp((width - 1.0).floor().max(1.0)),
            cell: Lp(words.ascii[usize::from(b'0' - b' ')]),
            last_empty: true,
            words: Some(words),
            hang: false,
        }
    }

    /// The text of the view of words that KIND is; none for any other block.
    pub(crate) fn words_text(&self, kind: &Kind) -> Option<String> {
        let p = self.words_pane(kind)?;
        let st = self.store.state();
        let buf = st.docs.get(st.view(p.n).ok()?.doc).ok()?.buffer();
        Some(buf.slice(0..buf.len_chars()))
    }

    /// Whether view V has no text, also none that is still composed.
    pub(super) fn is_blank(&self, v: Obj<ViewModel>) -> bool {
        let st = self.store.state();
        let empty = |p: &Pane| {
            let doc = st.docs.get(st.view(p.n).ok()?.doc).ok()?;
            Some(p.preedit.is_none() && doc.buffer().len_chars() == 0)
        };
        self.panes.get(&v.key()).and_then(empty).unwrap_or(false)
    }

    fn words_pane(&self, kind: &Kind) -> Option<&Pane> {
        match kind {
            Kind::View(v) if v.gutter == Gutter::Words => match v.src {
                Source::View(o) => self.panes.get(&o.key()),
                Source::Excerpts(_) => None,
            },
            _ => None,
        }
    }

    /// How many rows the view of words that KIND is has when it is WIDTH wide.
    pub(crate) fn words_rows(
        &mut self,
        b: &saman::Blocking,
        fonts: (&Fonts, &Scale),
        kind: &Kind,
        width: f32,
    ) -> Option<u64> {
        let key = self.words_pane(kind)?.obj.key();
        let cfg = self.words_cfg(b, fonts, width);
        let store = self.store.clone();
        let st = store.state();
        let p = self.panes.get_mut(&key)?;
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let caret = view.cursors.get(st.me, buf).ok()?.first().map(|s| s.head);
        rows::sync_map(p, buf, view, cfg, caret).ok()?;
        p.map.as_ref().map(|m| m.display_lines().max(1))
    }
}

impl Documents {
    /// A new view of document DOC for [`super::ViewBlock::words`]: its lines go on in the next row. The user's cursor
    /// is at the end of the text: the text of a field can be here before its view, and the user writes on after it.
    pub fn open_words(
        &mut self,
        e: &mut Engine,
        doc: skra::DocId,
    ) -> villa::Result<Obj<ViewModel>> {
        let v = self.open_view(e, doc)?;
        let n = self.pane(v)?.n;
        self.text.store.update(|s| {
            if let Some(view) = s.views.get_mut(&n) {
                view.wrap = skjal::Wrap::Soft;
                view.chosen_wrap = Some(skjal::Wrap::Soft);
            }
        });
        let end = self.text_doc(doc, |d| d.buffer().len_chars())?;
        let me = self.user_writer();
        self.set_cursors(e, v, me, &[skjal::Sel::caret(end)])?;
        Ok(v)
    }

    /// The text of document DOC is WORDS from now on: one step of the user while a view shows it, which an undo takes back.
    /// The user's cursor of each of its views is at its end.
    pub fn put_words(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        doc: skra::DocId,
        words: &str,
    ) -> villa::Result<()> {
        let me = self.user_writer();
        let del = self.text_doc(doc, |d| d.buffer().len_chars())?;
        if del == 0 && words.is_empty() {
            return Ok(());
        }
        let edits = vec![vefr::Edit {
            at: 0,
            del,
            ins: words.to_owned(),
        }];
        let over: Vec<Obj<ViewModel>> = {
            let st = self.text.store.state();
            let panes = self.text.panes.values();
            panes
                .filter(|p| st.view(p.n).is_ok_and(|v| v.doc == doc))
                .map(|p| p.obj)
                .collect()
        };
        let end = skjal::Sel::caret(words.chars().count());
        let Some((first, others)) = over.split_first() else {
            self.write_text(b, e, doc, me, edits)?;
            return Ok(());
        };
        self.step_view(b, e, *first, |_, _| {
            Some(crate::store::Typed {
                edits,
                after: vec![end],
                how: skjal::How::Make,
                made: skra::Made::Other,
            })
        })?;
        for v in others.iter().copied() {
            self.set_cursors(e, v, me, &[end])?;
        }
        Ok(())
    }
}
