//! The part of a conversation that a view holds (docs/develop/agents-panel.md, "A conversation"). The hub has the whole one,
//! and a view holds the blocks round the place where the user reads: near an edge it asks for more, and it gives up as many
//! at the other side. What changes while the view is open comes as news, and each has a number, so none is lost and none
//! counts two times. Pure: questions go out of it, answers and news come in.

use std::collections::VecDeque;
use std::sync::Arc;

use runstav::methods::agent_talk::{
    AgentTalk, BlockBody, Talk as WireTalk, TalkBlock, TalkSource, TalkTail,
};

use super::words::{self, Part};

/// What a view holds at most.
const BLOCKS: usize = 600;
const BYTES: usize = 4 << 20;

/// With fewer blocks than this between the place of the user and an edge, more are asked for.
const NEAR: usize = 60;

/// How many blocks a page has.
pub(super) const PAGE: u32 = 200;

/// A block with its text in parts. The task that got it makes it, not the window's thread.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Held {
    pub id: u64,
    pub body: Arc<BlockBody>,
    pub parts: Arc<Vec<Arc<Part>>>,
    bytes: usize,
}

impl Held {
    pub(super) fn of(block: TalkBlock) -> Held {
        let (parts, bytes) = match &block.body {
            BlockBody::You { text, .. } => (words::plain(text), text.len()),
            BlockBody::Text { text, .. } => (words::parts(text), text.len()),
            BlockBody::Finding { conclusion, text } => {
                let mut parts = words::strong(conclusion);
                parts.extend(words::parts(text));
                (parts, conclusion.len() + text.len())
            }
            _ => (Vec::new(), 0),
        };
        Held {
            id: block.id,
            body: Arc::new(block.body),
            parts: Arc::new(parts.into_iter().map(Arc::new).collect()),
            bytes: bytes + 200,
        }
    }
}

/// An answer to `agents/talk/open` or `agents/talk/page`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Page {
    source: TalkSource,
    epoch: u64,
    seq: u64,
    blocks: Vec<Held>,
    earlier: bool,
    later: bool,
    tail: TalkTail,
}

impl Page {
    pub(super) fn of(t: WireTalk) -> Page {
        Page {
            source: t.source,
            epoch: t.epoch,
            seq: t.seq,
            blocks: t.blocks.into_iter().map(Held::of).collect(),
            earlier: t.earlier,
            later: t.later,
            tail: t.tail,
        }
    }
}

/// The event `agent-talk`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct News {
    pub session: String,
    epoch: u64,
    seq: u64,
    from: Option<u64>,
    blocks: Vec<Held>,
    tail: Option<TalkTail>,
    reset: bool,
}

impl News {
    pub(super) fn of(t: AgentTalk) -> News {
        News {
            session: t.session,
            epoch: t.epoch,
            seq: t.seq,
            from: t.from,
            blocks: t.blocks.into_iter().map(Held::of).collect(),
            tail: t.tail,
            reset: t.reset,
        }
    }
}

/// What the hub is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Want {
    /// The last blocks, and the news from now on.
    Open,
    /// Those before this one, or after it.
    Before(u64),
    After(u64),
    /// Those round this one: the user reads there.
    Around(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ask {
    pub number: u64,
    pub want: Want,
    pub epoch: u64,
}

/// What a view knows of its conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Known {
    /// It was not read yet.
    Reads,
    Here,
    /// There is none.
    Nothing,
    /// It could not be read, and why.
    Unread(String),
}

/// The part of the conversation of a session that one view holds.
#[derive(Debug)]
pub(super) struct Talk {
    pub session: String,
    pub known: Known,
    epoch: u64,
    seq: u64,
    pub blocks: VecDeque<Held>,
    pub earlier: bool,
    pub later: bool,
    pub tail: TalkTail,
    /// The question on its way.
    asked: Option<(u64, Want)>,
    /// The next one, and one that failed: it is not asked again by itself.
    next: Option<Want>,
    failed: Option<Want>,
    /// The conversation has to be opened (again).
    again: bool,
    /// The place where the user reads is of an earlier run of the editor: its block counts in the numbers that come.
    older: bool,
    /// The news that came while an answer was on its way.
    waiting: Vec<News>,
    /// The block at the top of the view, when the user is away from the end, and the last block when they left it.
    reads: Option<u64>,
    left: Option<u64>,
    /// Another number after each change, and after each change of what the numbers of the blocks mean.
    pub revision: u64,
    pub generation: u64,
}

impl Talk {
    pub(super) fn new(session: &str) -> Talk {
        Talk {
            session: session.to_owned(),
            known: Known::Reads,
            epoch: 0,
            seq: 0,
            blocks: VecDeque::new(),
            earlier: false,
            later: false,
            tail: TalkTail::default(),
            asked: None,
            next: None,
            failed: None,
            again: true,
            older: false,
            waiting: Vec::new(),
            reads: None,
            left: None,
            revision: 1,
            generation: 0,
        }
    }

    /// The conversation of SESSION again, of which the user read block AT when it had the number EPOCH: the part round that
    /// block is read, when it still has that number. No EPOCH: an earlier run of the editor kept the place. The hub counted
    /// the blocks again since then, and the same conversation gives the same count.
    pub(super) fn resume(session: &str, epoch: Option<u64>, at: u64) -> Talk {
        Talk {
            epoch: epoch.unwrap_or(0),
            older: epoch.is_none(),
            reads: Some(at),
            ..Talk::new(session)
        }
    }

    /// The question that has to be asked now; its number is the next one after LAST.
    pub(super) fn next(&mut self, last: &mut u64) -> Option<Ask> {
        if self.asked.is_some() {
            return None;
        }
        let want = if self.again {
            Want::Open
        } else {
            self.next.take()?
        };
        (self.again, self.next) = (false, None);
        *last += 1;
        self.asked = Some((*last, want));
        Some(Ask {
            number: *last,
            want,
            epoch: self.epoch,
        })
    }

    /// The connection is another one: what was asked of the one before has no answer, and its news stopped.
    pub(super) fn connected(&mut self) {
        (self.asked, self.next, self.failed) = (None, None, None);
        self.waiting.clear();
        self.again = true;
    }

    /// What could not be read is asked for again: the user wants it.
    pub(super) fn try_again(&mut self) {
        self.failed = None;
        self.again |= matches!(self.known, Known::Unread(_));
        self.revision += 1;
    }

    /// The answer to the question NUMBER; whether something changed.
    pub(super) fn answered(&mut self, number: u64, answer: Result<Page, String>) -> bool {
        let Some((_, want)) = self.asked.take_if(|a| a.0 == number) else {
            return false;
        };
        match answer {
            Ok(page) => self.took(want, page),
            Err(why) => {
                self.failed = Some(want);
                if want == Want::Open && self.blocks.is_empty() {
                    self.known = Known::Unread(why);
                }
            }
        }
        self.revision += 1;
        for news in std::mem::take(&mut self.waiting) {
            self.take(news);
        }
        true
    }

    fn took(&mut self, want: Want, page: Page) {
        let same = page.epoch == self.epoch && self.known == Known::Here;
        if want != Want::Open && !same {
            // the numbers mean other blocks now
            self.again = true;
            return;
        }
        match want {
            Want::Before(first) => {
                // the part moved on while the answer came: it is asked for again
                if self.blocks.front().is_none_or(|b| b.id != first) {
                    return;
                }
                self.earlier = page.earlier;
                for b in page.blocks.into_iter().rev().filter(|b| b.id < first) {
                    self.blocks.push_front(b);
                }
                self.trim();
                return;
            }
            Want::After(last) => {
                if self.blocks.back().is_some_and(|b| b.id == last) {
                    let new = page.blocks.into_iter().filter(|b| b.id > last);
                    self.blocks.extend(new);
                    self.later = page.later;
                }
            }
            Want::Around(at) => {
                if page.blocks.is_empty() {
                    self.reads = None;
                    self.again = true;
                    return;
                }
                self.replace(page.blocks, page.earlier, page.later);
                if self.place_of(at).is_none() {
                    self.reads = self.blocks.front().map(|b| b.id);
                }
            }
            Want::Open => {
                let same = (std::mem::take(&mut self.older) || page.epoch == self.epoch)
                    && matches!(self.known, Known::Here | Known::Reads);
                self.known = match page.source {
                    TalkSource::Live | TalkSource::Stored => Known::Here,
                    TalkSource::Gone => Known::Nothing,
                    TalkSource::Unreadable { why } => Known::Unread(why),
                };
                if !same {
                    self.generation += 1;
                    (self.reads, self.left) = (None, None);
                }
                self.epoch = page.epoch;
                let first = page.blocks.first().map(|b| b.id);
                let reads = self.reads.filter(|r| first.is_some_and(|f| *r < f));
                match reads {
                    // the user reads what is before these: the part round that place comes, and nothing moves until then
                    Some(at) => {
                        self.next = Some(Want::Around(at));
                        self.later = true;
                    }
                    None => self.replace(page.blocks, page.earlier, page.later),
                }
            }
        }
        (self.seq, self.tail) = (page.seq, page.tail);
        self.trim();
    }

    fn replace(&mut self, blocks: Vec<Held>, earlier: bool, later: bool) {
        self.blocks = blocks.into();
        (self.earlier, self.later) = (earlier, later);
    }

    /// NEWS of the session came; whether something changed.
    pub(super) fn news(&mut self, news: News) -> bool {
        // an answer that is on its way can have it in it already
        if matches!(
            self.asked,
            Some((_, Want::Open | Want::After(_) | Want::Around(_)))
        ) {
            self.waiting.push(news);
            return false;
        }
        self.take(news)
    }

    fn take(&mut self, news: News) -> bool {
        if news.reset || news.epoch != self.epoch {
            self.again = true;
            return false;
        }
        if news.seq <= self.seq {
            return false;
        }
        if news.seq != self.seq + 1 {
            self.again = true;
            return false;
        }
        self.seq = news.seq;
        self.revision += 1;
        if let Some(tail) = news.tail {
            self.tail = tail;
        }
        let Some(from) = news.from else {
            return true;
        };
        let ends = self.blocks.front().map(|b| b.id);
        let ends = ends.zip(self.blocks.back().map(|b| b.id));
        match ends {
            // the part ends before the change
            Some((_, last)) if self.later && from > last => {}
            Some((first, _)) if from < first => {
                self.replace(news.blocks, from > 0, false);
            }
            _ => {
                while self.blocks.back().is_some_and(|b| b.id >= from) {
                    self.blocks.pop_back();
                }
                self.blocks.extend(news.blocks);
                self.later = false;
            }
        }
        self.trim();
        true
    }

    /// No more is held than the limit: what goes is at the side that is farther from the place of the user.
    fn trim(&mut self) {
        let mut bytes: usize = self.blocks.iter().map(|b| b.bytes).sum();
        let mut at = self
            .reads
            .and_then(|r| self.place_of(r))
            .unwrap_or(self.blocks.len());
        while self.blocks.len() > 1 && (self.blocks.len() > BLOCKS || bytes > BYTES) {
            let gone = if at > self.blocks.len() / 2 {
                self.earlier = true;
                at -= 1;
                self.blocks.pop_front()
            } else {
                self.later = true;
                self.blocks.pop_back()
            };
            bytes -= gone.map_or(0, |b| b.bytes);
        }
    }

    /// The place of block ID, or of the one that came to its place.
    fn place_of(&self, id: u64) -> Option<usize> {
        let at = self.blocks.partition_point(|b| b.id <= id);
        at.checked_sub(1)
    }

    /// The block AT is at the top of the view; none: the view stands at its end. The part round it is asked for.
    pub(super) fn reads(&mut self, at: Option<u64>) {
        if self.reads.is_none() && at.is_some() {
            self.left = self.blocks.back().map(|b| b.id);
            self.revision += 1;
        } else if self.reads.is_some() && at.is_none() {
            self.left = None;
            self.revision += 1;
        }
        self.reads = at;
        let (Some(first), Some(last)) = (self.blocks.front(), self.blocks.back()) else {
            return;
        };
        let (first, last) = (first.id, last.id);
        let end = self.blocks.len() - 1;
        let place = at.and_then(|a| self.place_of(a)).unwrap_or(match at {
            Some(_) => 0,
            None => end,
        });
        let want = if self.earlier && place < NEAR {
            Some(Want::Before(first))
        } else if self.later && end - place < NEAR {
            Some(Want::After(last))
        } else {
            None
        };
        if !matches!(self.next, Some(Want::Around(_))) {
            self.next = want.filter(|w| self.failed != Some(*w));
        }
    }

    /// The user goes to the end; the end is asked for when it is not in the part.
    pub(super) fn go_to_end(&mut self) {
        (self.reads, self.left) = (None, None);
        self.again |= self.later;
        self.revision += 1;
    }

    /// While the user is away from the end: how many blocks are new since they left it; 0 when none is, or when nobody
    /// knows.
    pub(super) fn newer(&self) -> Option<usize> {
        self.reads?;
        let left = self.left.filter(|_| !self.later);
        Some(left.map_or(0, |left| {
            self.blocks.iter().rev().take_while(|b| b.id > left).count()
        }))
    }

    /// What is before the first block was asked for and did not come: it is not asked for again by itself.
    pub(super) fn earlier_failed(&self) -> bool {
        matches!(self.failed, Some(Want::Before(_)))
    }

    /// The numbers with which the blocks are asked for.
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: u64) -> TalkBlock {
        TalkBlock {
            id,
            body: BlockBody::Text {
                text: format!("text {id}"),
                more: false,
            },
        }
    }

    fn page(epoch: u64, seq: u64, ids: std::ops::Range<u64>, all: u64) -> Page {
        Page::of(WireTalk {
            source: TalkSource::Live,
            epoch,
            seq,
            earlier: ids.start > 0,
            later: ids.end < all,
            blocks: ids.map(block).collect(),
            tail: TalkTail::default(),
        })
    }

    fn news(epoch: u64, seq: u64, ids: std::ops::Range<u64>) -> News {
        News::of(AgentTalk {
            session: "s".into(),
            epoch,
            seq,
            from: Some(ids.start),
            blocks: ids.map(block).collect(),
            tail: None,
            reset: false,
        })
    }

    fn ids(t: &Talk) -> (u64, u64) {
        let id = |b: Option<&Held>| b.expect("a block").id;
        assert!(
            t.blocks
                .iter()
                .zip(t.blocks.iter().skip(1))
                .all(|(a, b)| a.id + 1 == b.id),
            "no hole"
        );
        (id(t.blocks.front()), id(t.blocks.back()))
    }

    fn opened(ids: std::ops::Range<u64>, all: u64) -> (Talk, u64) {
        let (mut t, mut last) = (Talk::new("s"), 0);
        let ask = t.next(&mut last).expect("a question");
        assert_eq!(ask.want, Want::Open);
        assert!(t.next(&mut last).is_none(), "one at a time");
        assert!(t.answered(ask.number, Ok(page(7, 10, ids, all))));
        (t, last)
    }

    #[test]
    fn news_that_the_answer_has_is_not_taken_again_and_a_hole_opens_it_again() {
        let (mut t, mut last) = (Talk::new("s"), 0);
        let ask = t.next(&mut last).expect("a question");
        // news before the answer: one that it has, and one that it has not
        assert!(!t.news(news(7, 10, 90..100)));
        assert!(!t.news(news(7, 11, 100..102)));
        assert!(t.answered(ask.number, Ok(page(7, 10, 0..100, 100))));
        assert_eq!(ids(&t), (0, 101));
        assert!(!t.news(news(7, 11, 100..101)), "told two times");
        assert!(t.news(news(7, 12, 101..103)));
        assert_eq!(ids(&t), (0, 102));
        assert!(t.next(&mut last).is_none());
        assert!(!t.news(news(7, 14, 110..111)));
        assert_eq!(t.next(&mut last).map(|a| a.want), Some(Want::Open));
    }

    #[test]
    fn an_answer_of_another_time_changes_nothing() {
        let (mut t, mut last) = opened(0..5, 5);
        assert!(!t.answered(last, Ok(page(7, 10, 0..2, 2))));
        t.connected();
        let ask = t.next(&mut last).expect("opened again");
        assert!(!t.answered(ask.number - 1, Ok(page(7, 10, 0..2, 2))));
        assert_eq!(ids(&t), (0, 4));
    }

    #[test]
    fn a_long_conversation_holds_the_part_round_the_place_of_the_user() {
        const ALL: u64 = 10_000;
        let (mut t, mut last) = opened(ALL - 100..ALL, ALL);
        let mut at = ALL - 50;
        let mut pages = 0;
        while at > 0 {
            at = at.saturating_sub(37).max(ids(&t).0);
            t.reads(Some(at));
            if let Some(ask) = t.next(&mut last) {
                let Want::Before(first) = ask.want else {
                    panic!("{ask:?}");
                };
                let from = first.saturating_sub(u64::from(PAGE));
                assert!(t.answered(ask.number, Ok(page(7, 10, from..first, ALL))));
                pages += 1;
            }
            assert!(t.blocks.len() <= BLOCKS);
            let (first, end) = ids(&t);
            assert!((first..=end).contains(&at), "{at} in {first}..={end}");
        }
        assert!(pages >= 48 && t.later && !t.earlier, "{pages}");
        // what is new changes nothing here, and the end is read again when the user wants it
        assert!(t.news(news(7, 11, ALL..ALL + 1)));
        assert_eq!(t.newer(), Some(0));
        assert!(ids(&t).1 < ALL);
        t.go_to_end();
        assert_eq!(t.next(&mut last).map(|a| a.want), Some(Want::Open));
    }

    #[test]
    fn what_is_new_is_counted_from_where_the_user_left_the_end() {
        let (mut t, _) = opened(0..100, 100);
        assert_eq!(t.newer(), None);
        t.reads(Some(80));
        assert_eq!(t.newer(), Some(0));
        // the last block goes on, and three come
        assert!(t.news(news(7, 11, 99..103)));
        assert_eq!(t.newer(), Some(3));
        t.reads(None);
        assert_eq!(t.newer(), None);
    }

    #[test]
    fn after_another_connection_the_user_reads_at_the_same_block() {
        let (mut t, mut last) = opened(100..200, 200);
        t.reads(Some(120));
        t.connected();
        let ask = t.next(&mut last).expect("opened again");
        assert!(t.answered(ask.number, Ok(page(7, 30, 300..400, 400))));
        assert_eq!(ids(&t), (100, 199), "nothing moves yet");
        let ask = t.next(&mut last).expect("the part");
        assert_eq!(ask.want, Want::Around(120));
        assert!(!t.news(news(7, 31, 400..401)));
        assert!(t.answered(ask.number, Ok(page(7, 30, 70..270, 401))));
        assert_eq!(ids(&t), (70, 269));
        assert!(t.later);
        // another run of the agent: the numbers mean other blocks
        let before = t.generation;
        assert!(!t.news(news(8, 1, 0..1)));
        let ask = t.next(&mut last).expect("opened again");
        assert_eq!(ask.want, Want::Open);
        assert!(t.answered(ask.number, Ok(page(8, 1, 0..1, 1))));
        assert_eq!((ids(&t), t.newer()), ((0, 0), None));
        assert_eq!(t.generation, before + 1);
    }

    #[test]
    fn a_conversation_that_is_opened_again_stands_where_the_user_read() {
        let (mut t, mut last) = (Talk::resume("s", Some(7), 120), 0);
        let ask = t.next(&mut last).expect("a question");
        assert!(t.answered(ask.number, Ok(page(7, 30, 300..400, 400))));
        assert!(t.blocks.is_empty(), "not the end, and then the place");
        let ask = t.next(&mut last).expect("the part");
        assert_eq!(ask.want, Want::Around(120));
        assert!(t.answered(ask.number, Ok(page(7, 30, 70..270, 400))));
        assert_eq!(ids(&t), (70, 269));
        // the numbers mean other blocks now: the end shows
        let (mut t, mut last) = (Talk::resume("s", Some(6), 120), 0);
        let ask = t.next(&mut last).expect("a question");
        assert!(t.answered(ask.number, Ok(page(7, 30, 300..400, 400))));
        assert_eq!((ids(&t), t.newer()), ((300, 399), None));
        // an earlier run of the editor kept the place: it holds for the first numbers that come, and for no others
        let (mut t, mut last) = (Talk::resume("s", None, 120), 0);
        let ask = t.next(&mut last).expect("a question");
        assert!(t.answered(ask.number, Ok(page(7, 30, 300..400, 400))));
        let ask = t.next(&mut last).expect("the part");
        assert_eq!(
            (ask.want, ask.epoch, t.generation),
            (Want::Around(120), 7, 0)
        );
        t.connected();
        let ask = t.next(&mut last).expect("opened again");
        assert!(t.answered(ask.number, Ok(page(8, 30, 300..400, 400))));
        assert_eq!((ids(&t), t.generation), ((300, 399), 1));
    }

    #[test]
    fn a_page_that_failed_is_not_asked_for_again_by_itself() {
        let (mut t, mut last) = opened(100..200, 200);
        t.reads(Some(110));
        let ask = t.next(&mut last).expect("more");
        assert!(t.answered(ask.number, Err("no".into())));
        t.reads(Some(110));
        assert!(t.next(&mut last).is_none() && t.earlier_failed());
        t.try_again();
        t.reads(Some(110));
        assert!(matches!(
            t.next(&mut last).map(|a| a.want),
            Some(Want::Before(100))
        ));
        t.connected();
        assert!(t.next(&mut last).is_some());
    }

    #[test]
    fn a_long_text_counts_for_the_limit() {
        let (mut t, _) = opened(0..1, 1);
        for i in 1..100u64 {
            let text = "x ".repeat(32 << 10);
            let body = BlockBody::Text { text, more: true };
            let blocks = vec![TalkBlock { id: i, body }];
            assert!(t.news(News::of(AgentTalk {
                session: "s".into(),
                epoch: 7,
                seq: 10 + i,
                from: Some(i),
                blocks,
                tail: None,
                reset: false,
            })));
            let bytes: usize = t.blocks.iter().map(|b| b.bytes).sum();
            assert!(bytes <= BYTES);
        }
        assert!(t.earlier && !t.later);
        assert_eq!(ids(&t).1, 99);
    }
}
