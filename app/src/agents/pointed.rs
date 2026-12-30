//! What a menu is about in the Agents panel and in a conversation: the thing that was clicked, by what stays the same,
//! whatever is selected ([`crate::menus`]). The earlier conversations are in [`super::earlier`].

use kvardi::Lp;
use mynd::BlockId;
use tafl::AnyObj;

use super::chat::Place;
use super::start::{self, Chooses};
use super::view::{Pick, Side};
use super::{earlier, list, rows, talk};
use crate::frame::{App, Changed};
use crate::menus::Target;

/// What the user can do with a thing: commands with their words.
type Acts = Vec<(&'static str, &'static str)>;

impl App {
    /// The command ID on the agent AGENT, which window OS shows, whatever is selected there. It is selected then.
    pub(crate) fn act_on_agent(
        &mut self,
        os: u64,
        id: &str,
        agent: &str,
    ) -> villa::Result<Changed> {
        let feed = self.team.feed.as_ref();
        if feed.and_then(|f| f.row(agent)).is_none() {
            return Err(villa::Error::not_found(
                "This agent is not in the list any more.",
            ));
        }
        self.choose_agent(os, agent);
        // it is about the agent of the panel, also when a conversation in a tab has the keys
        let panel = self.team.views.get(&os).map(|v| v.core.page.erase());
        self.agents_command(os, id, panel)
    }

    /// The agent AGENT is selected in window OS.
    pub(crate) fn choose_agent(&mut self, os: u64, agent: &str) {
        if let Some(v) = self.team.views.get_mut(&os) {
            v.choose(Pick::Agent(agent.to_owned()));
        }
    }

    /// What the user can do with the agent AGENT now; none while the hub is away.
    pub(crate) fn agent_acts(&self, agent: &str) -> Acts {
        self.acts_of(agent, self.talk_is_open(agent))
    }

    /// [`App::agent_acts`]; READS: its conversation is open where the menu is.
    fn acts_of(&self, agent: &str, reads: bool) -> Acts {
        let row = self.team.feed.as_ref().and_then(|f| f.row(agent));
        let row = row.filter(|_| !self.agents_away());
        let acts = row.map(|row| rows::menu(row, &rows::row_state(row), reads));
        acts.into_iter().flatten().map(rows::Act::command).collect()
    }

    /// What the user can do with the agent of the conversation in tab TAB.
    pub(crate) fn talk_acts(&self, tab: u64) -> Acts {
        let agent = self.session_at(Place::Tab(tab));
        agent.map_or_else(Vec::new, |agent| self.acts_of(&agent, true))
    }

    /// Whether the agent of ON works now.
    pub(crate) fn agent_works(&self, on: &Target) -> bool {
        let agent = match on {
            Target::Agent(agent) => Some(agent.clone()),
            Target::Talk(tab) => self.session_at(Place::Tab(*tab)),
            _ => None,
        };
        agent.is_some_and(|a| self.agent_row(&a).is_some_and(|r| r.working))
    }

    /// The command ID on the agent of the conversation in tab TAB, from window OS.
    pub(crate) fn act_on_talk(&mut self, os: u64, id: &str, tab: u64) -> villa::Result<Changed> {
        let chat = self.team.chats.get(Place::Tab(tab));
        let gone = || villa::Error::not_found("This conversation is not open any more.");
        let page = chat.map(|c| c.core.page.erase()).ok_or_else(gone)?;
        self.agents_command(os, id, Some(page))
    }

    /// The agent that the object IT of the panel of window OS is.
    pub(crate) fn agent_at(&self, os: u64, it: AnyObj) -> Option<String> {
        match self.team.views.get(&os)?.item_of(it)? {
            Pick::Agent(id) => Some(id),
            Pick::Heading(_) => None,
        }
    }

    /// The agent that is selected in the list of window OS, which has its keys, and the block of its row.
    pub(crate) fn agent_with_keys(&self, os: u64) -> Option<(String, Option<BlockId>)> {
        let docs = self.docs.docs();
        let list = docs
            .focused(os)
            .filter(|b| docs.tag(*b) == Some(&list::panel(os)))?;
        let v = self.team.views.get(&os)?;
        let row = v.picked().and_then(|o| docs.item_block(list, o.key()));
        match v.pick()? {
            Pick::Agent(id) => Some((id.clone(), row)),
            Pick::Heading(_) => None,
        }
    }

    /// What the conversation of window OS that has the keys is about, and the button of its menu.
    pub(crate) fn talk_with_keys(&self, os: u64) -> Option<(Target, Option<BlockId>)> {
        let place = self.chat_with_keys(os)?;
        let on = self.talk_thing(place)?;
        let docs = self.docs.docs();
        let button = docs.tagged(os, &talk::more(&place.name()));
        Some((on, button.first().copied()))
    }

    fn talk_thing(&self, place: Place) -> Option<Target> {
        let os = match place {
            Place::Tab(tab) => return Some(Target::Talk(tab)),
            Place::Dock(os) => os,
        };
        if let Some(past) = self.team.chats.past_in(os) {
            return Some(Target::Kept(past.kept.saved.session()));
        }
        self.session_at(place).map(Target::Agent)
    }

    /// What a button or a field of the agents with the tag TAG in window OS has a menu of.
    pub(crate) fn agents_tagged(&self, os: u64, tag: &str) -> Option<Target> {
        if !tag.starts_with("agents-") {
            return None;
        }
        if tag == list::more(os) {
            return Some(Target::Agents);
        }
        if tag == earlier::more(os) {
            return Some(Target::Shelf);
        }
        let mut fields = [Chooses::Agent, Chooses::Folder].into_iter();
        if let Some(of) = fields.find(|of| tag == start::field_tag(os, *of)) {
            return Some(Target::Start(of));
        }
        self.talk_thing(self.team.chats.place_of_more(tag)?)
    }

    /// The menu of the button "What you can do" of the panel of window OS opens, for a picture.
    pub(crate) fn agents_more(&mut self, b: &saman::Blocking, os: u64) {
        let talk = talk::more(&Place::Dock(os).name());
        let tag = if self.team.chats.reads(os) {
            talk
        } else {
            list::more(os)
        };
        let docs = self.docs.documents();
        if let Some(b) = docs.tagged(os, &tag).first().copied() {
            docs.set_focus(os, b);
        }
        self.run_menu(b, os, crate::menus::Ask::Keys);
    }

    /// Whether the panel of window OS shows its list.
    pub(crate) fn agents_listed(&self, os: u64) -> bool {
        self.agents_side(os) == Some(Side::List)
    }

    /// What the panel of window OS shows; none: it does not show, or it shows a conversation.
    pub(super) fn agents_side(&self, os: u64) -> Option<Side> {
        let shows = self.agents_shown(os) && !self.team.chats.reads(os);
        let v = self.team.views.get(&os).filter(|_| shows)?;
        Some(v.side)
    }

    /// AT in window OS is in its panel, over which a question stands.
    pub(crate) fn agents_ask_at(&self, os: u64, at: (Lp, Lp)) -> bool {
        if !self.agents_ask_over(os) {
            return false;
        }
        let docs = self.docs.docs();
        let whole = docs.tagged(os, &list::whole(os)).into_iter().next();
        let rect = whole.and_then(|b| docs.placed(b)).map(|p| p.rect);
        rect.is_some_and(|r| r.contains(at))
    }
}
