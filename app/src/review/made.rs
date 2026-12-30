//! What a picture (`drgnx scene`) shows of a review: the hub's answers are made by hand, with no hub.

use runstav::methods::review::NoUndo;
use serde_json::Value;

use super::feed::Want;
use super::rows::Pick;
use super::tab::Did;
use super::{Of, View};
use crate::frame::App;

impl App {
    /// The hub said ANSWERS at the time NOW, and it is asked for nothing.
    pub(crate) fn hold_made_reviews(
        &mut self,
        answers: Vec<(Want, Value)>,
        now: f64,
    ) -> villa::Result<()> {
        self.reviews.feed.made = true;
        for (want, value) in answers {
            let answer = want.answer(value).map_err(villa::Error::internal)?;
            self.reviews.feed.put(want, answer, now);
        }
        Ok(())
    }

    fn made_view(&mut self, os: u64) -> Option<&mut View> {
        let mut open = self.reviews.open.values_mut();
        open.find(|v| v.os == os && v.front)
    }

    /// The file PATH is selected in the review or the card of window OS (empty: the one that it selects itself). TEXT: a
    /// narrow page shows its text.
    pub(crate) fn pick_made_file(&mut self, os: u64, path: &str, text: bool) {
        if let Some(v) = self.made_view(os) {
            if !path.is_empty() {
                v.choose(Pick::File(path.to_owned()));
            }
            (v.text_open, v.select, v.dirty) = (text, true, true);
        }
    }

    /// The hub did not undo a change of PATH, because of WHY.
    pub(crate) fn refuse_made(&mut self, os: u64, path: &str, why: NoUndo) {
        if let Some(v) = self.made_view(os)
            && let Of::Review(t) = &mut v.of
        {
            t.said = Some((path.to_owned(), Did::Undone, why));
            v.dirty = true;
        }
    }
}
