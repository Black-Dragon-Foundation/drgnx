//! What the user does in the Agents panel: its commands, its keys, and what is asked of the hub for them. A command is about
//! the agent that is selected in its window, and only while the panel shows there. An answer is only for the question
//! that was on the screen when the user pressed the key or the button.

use std::path::Path;
use std::sync::Arc;

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::agent_rows::{AgentRow, RefusalData, RowLife};
use runstav::methods::agents::{BackgroundItem, BackgroundKind, Transcript};
use serde_json::{Value, json};
use smidja::{FocusTarget, Origin, Region, Vis};
use tafl::AnyObj;
use tidindi::{Action, DedupTag, Level, Notice};

use super::ask::Item;
use super::chat::Place;
use super::earlier::Delete;
use super::list;
use super::rows::{self, Group, RowState};
use super::start::Chooses;
use super::view::{Open, Pick, Side, limit_of};
use super::{AskKey, Got, Hurry, SHOW_AGENT, Told, Undo, drafts};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The key that runs now: the question that the screen showed when it was pressed, and whether it is held.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Press {
    pub seen: Option<AskKey>,
    pub held: bool,
    /// What the reviews and the undo cards showed then ([`crate::review`]).
    pub review: u64,
    /// The list of completions that was there then ([`crate::complete`]); 0 for none.
    pub list: u64,
    /// The AI text that was there then; 0 for none.
    pub text: u64,
}

fn invalid(why: &str) -> villa::Error {
    villa::Error::invalid(why)
}

impl App {
    /// The list of completions that the running key saw; none while no key of the queue runs.
    pub(crate) fn pressed_list(&self) -> Option<u64> {
        self.team.press.as_ref().map(|p| p.list)
    }

    /// The AI text that the running key saw; none while no key of the queue runs.
    pub(crate) fn pressed_text(&self) -> Option<u64> {
        self.team.press.as_ref().map(|p| p.text)
    }

    /// The key that runs from now on was pressed as PRESS says; none: no key runs.
    pub(crate) fn agents_pressed(&mut self, press: Option<Press>) {
        self.team.press = press;
    }

    /// The question that window OS shows on its screen.
    pub(crate) fn agents_seen(&self, os: u64) -> Option<AskKey> {
        self.windows.get(&os).and_then(|w| w.ask_seen.clone())
    }

    /// The command ID of the panel, on the object ARG, in window OS.
    pub(crate) fn agents_command(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        // an act is about what is selected and asked now
        self.sync_agents();
        // the user does something else: a conversation that was to open does not come in between
        self.team.expect.remove(&os);
        match id {
            "agent.focus" => self.show_agents(os)?,
            "agent.close-drawer" => return Ok(self.close_agents_drawer(os)),
            "agent.toggle" => self.toggle_agents(os)?,
            "agent.new" => self.open_start(os)?,
            "agent.start" => self.start_agent(os)?,
            "agent.pick-agent" => self.pick_start(os, Chooses::Agent)?,
            "agent.pick-folder" => self.pick_start(os, Chooses::Folder)?,
            "agent.read-agents" => self.read_profiles_again(),
            "agent.earlier" => self.open_shelf(os)?,
            "agent.read-earlier" => self.read_shelf_again(os),
            "agent.more-earlier" => self.more_of_shelf(os),
            "agent.open-earlier" => self.open_kept(os, arg)?,
            "agent.go-on" => self.go_on(os, arg)?,
            "agent.how-to-sign-in" | "agent.how-to-install" => {
                let help = if id == "agent.how-to-install" {
                    crate::guide::Help::Install
                } else {
                    crate::guide::Help::SignIn
                };
                let sign = self.sign_of(os, arg.as_ref());
                self.open_guide(os, crate::guide::page_of(&sign), help)?;
            }
            "agent.delete-conversation" => self.ask_delete(os, arg)?,
            "agent.delete-all-conversations" => {
                let side = self.team.views.get(&os).map(|v| v.side);
                if side != Some(Side::Earlier) || !self.agents_shown(os) {
                    self.open_shelf(os)?;
                }
                self.ask_before_all(os, false);
            }
            "agent.delete-yes" | "agent.delete-here" | "agent.delete-all" => {
                let what = match (self.close_question(os), id) {
                    (Some(Open::Forget { session, .. }), "agent.delete-yes") => {
                        Delete::One(session)
                    }
                    (Some(Open::ForgetAll { here, .. }), "agent.delete-here") => Delete::Here(here),
                    (Some(Open::ForgetAll { all, .. }), "agent.delete-all") => Delete::All(all),
                    _ => return Ok(self.all_dirty()),
                };
                self.delete(os, what)?;
            }
            "agent.go-on-yes" => {
                let Some(Open::OtherService {
                    other,
                    folder,
                    shows,
                }) = self.close_question(os)
                else {
                    return Ok(self.all_dirty());
                };
                self.go_on_with_yes(os, other, folder, shows)?;
            }
            // back from the form, or from the earlier conversations
            "agent.back"
                if !self.team.chats.reads(os)
                    && self.chat_at(os, arg.as_ref()) == Place::Dock(os) =>
            {
                if let Some(v) = self.team.views.get_mut(&os) {
                    v.turn_to(Side::List);
                }
                self.agents_home(os);
            }
            "agent.next-needs-you" => return self.next_needs(os),
            "agent.show-project" => return self.show_other(os),
            "agent.connect" => self.say_connect(),
            "agent.rules" => self.open_rules(os)?,
            "agent.start-hub" => {
                let link = self.link.as_ref();
                let link = link.ok_or_else(|| invalid("The editor has no hub link."))?;
                link.hub().retry();
            }
            "agent.select" | "agent.open" if self.open_outside(os, arg) => {}
            // the click selected the row
            "agent.select" => {}
            "agent.new-here" => self.new_here(os)?,
            "agent.group" => {
                if let Some(v) = self.team.views.get_mut(&os)
                    && let Some(Pick::Heading(group)) = arg.and_then(|a| v.item_of(a))
                {
                    v.toggle(group);
                }
            }
            "agent.open"
            | "agent.back"
            | "agent.open-tab"
            | "agent.send"
            | "agent.queue-edit"
            | "agent.queue-drop"
            | "agent.mention"
            | "agent.show-question"
            | "agent.to-end"
            | "agent.read-again"
            | "agent.step"
            | "agent.step-more"
            | "agent.open-file" => {
                self.chat_act(os, id, arg.as_ref())?;
            }
            "agent.review" | "agent.told" | "agent.untell" | "agent.undo-turn"
            | "agent.show-undo" | "agent.take-back" | "review.undo-all" => {
                self.undo_act(os, id, arg)?;
            }
            "agent.copy-setup" => return Ok(self.copied_words(os, list::SETUP)),
            "agent.copy-draft" => {
                let lost = self.team.drafts.lost.values().map(|l| l.text.as_str());
                let words = lost.collect::<Vec<_>>().join("\n\n");
                return Ok(self.copied_words(os, &words));
            }
            "agent.show-more" => {
                let docs = self.docs.documents();
                // the keys go on with what the button began
                if docs.read_on(&mut self.engine, os, &list::card(os)) {
                    docs.want_list(os, &list::card(os));
                }
            }
            "agent.ask-values" => self.toggle_ask_values(os)?,
            "agent.values-more" => {
                let docs = self.docs.documents();
                if docs.read_on(&mut self.engine, os, &list::card_values(os)) {
                    docs.want_list(os, &list::card_values(os));
                }
            }
            "agent.dialog-no" => {
                self.close_question(os);
            }
            _ => {
                // the panel asks the user before it does these: it has to show the agent
                let asks = matches!(id, "agent.end" | "agent.raise-budget");
                if asks
                    && let tab @ Place::Tab(_) = self.chat_at(os, arg.as_ref())
                    && let Some(session) = self.session_at(tab)
                {
                    self.show_agent(os, &session)?;
                }
                self.agent_act(os, id, arg)?;
            }
        }
        self.sync_agents();
        Ok(self.all_dirty())
    }

    /// The commands on the selected agent.
    fn agent_act(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> villa::Result<()> {
        // a yes is for the agent of its question, whatever is selected now
        match id {
            "agent.end-yes" => {
                let Some(Open::End { session, .. }) = self.close_question(os) else {
                    return Ok(());
                };
                let by_id = json!({ "id": session });
                return self.ask_hub(os, "agent.end", "agents/kill", by_id, Undo::Nothing);
            }
            "agent.raise-yes" => return self.raise(os),
            _ => {}
        }
        let row = self.agent_of(os, arg.as_ref())?;
        let by_id = json!({ "id": row.id });
        match id {
            "agent.stop" => {
                if row.life == RowLife::Starting {
                    return self.ask_hub(os, "agent.stop", "agents/kill", by_id, Undo::Nothing);
                }
                if !row.working {
                    return Err(invalid("This agent does not work now."));
                }
                // the turn that the user saw: one that began after it is not stopped
                let turn = json!({ "id": row.id, "turn": row.turn });
                self.ask_hub(os, "agent.stop", "agents/stop", turn, Undo::Nothing)
            }
            "agent.resume" => {
                self.ask_hub(os, "agent.resume", "agents/resume", by_id, Undo::Nothing)
            }
            "agent.take-over" => {
                let method = "agents/wheel/take";
                self.ask_hub(os, "agent.take-over", method, by_id, Undo::Nothing)
            }
            "agent.give-back" => {
                let method = "agents/wheel/give";
                self.ask_hub(os, "agent.give-back", method, by_id, Undo::Nothing)
            }
            "agent.forget" => {
                let session = json!({ "session": row.id });
                self.ask_hub(os, "agent.forget", "agents/forget", session, Undo::Nothing)
            }
            "agent.end" => self.end_agent(os, &row),
            "agent.raise-budget" => self.ask_raise(os, &row),
            "agent.allow-once" | "agent.allow-chat" | "agent.deny" | "agent.answer" => {
                self.answer(os, id, arg, &row)
            }
            "agent.allow-again"
            | "agent.again-yes"
            | "agent.again-back"
            | "agent.again-chat"
            | "agent.again-project"
            | "agent.rule-wide"
            | "agent.rule-exact"
            | "agent.rule-history"
            | "agent.rule-place-0"
            | "agent.rule-place-1"
            | "agent.rule-place-2" => self.allow_again(os, id, &row),
            _ => Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
    }

    /// The agent that a command in window OS with the object ARG is about: the one of the conversation in a tab, or the
    /// one that is selected in the panel.
    pub(super) fn agent_of(&self, os: u64, arg: Option<&AnyObj>) -> villa::Result<AgentRow> {
        let place = self.chat_at(os, arg);
        if place == Place::Dock(os) {
            return self.picked_agent(os);
        }
        if self.agents_away() {
            return Err(villa::Error::unavailable("The hub is not connected."));
        }
        let session = self.session_at(place);
        let row = session.and_then(|s| self.team.row(&s));
        row.cloned()
            .ok_or_else(|| invalid("This conversation has ended."))
    }

    /// The agent that is selected in window OS, while its panel shows.
    fn picked_agent(&self, os: u64) -> villa::Result<AgentRow> {
        if !self.agents_shown(os) {
            return Err(invalid("Show the agents first and select one."));
        }
        if self.agents_away() {
            return Err(villa::Error::unavailable("The hub is not connected."));
        }
        let v = self.team.views.get(&os);
        let pick = v.filter(|v| v.side == Side::List).and_then(|v| v.pick());
        let row = match (pick, self.feed_at(os)) {
            (Some(Pick::Agent(id)), Some(feed)) => feed.row(id),
            _ => None,
        };
        row.cloned()
            .ok_or_else(|| invalid("Select an agent first."))
    }

    /// The hub is asked for METHOD with PARAMS, for the command ID of window OS. UNDO is what is shown as done already.
    pub(super) fn ask_hub(
        &self,
        os: u64,
        id: &'static str,
        method: &'static str,
        params: Value,
        undo: Undo,
    ) -> villa::Result<()> {
        let link = self.link.as_ref().ok_or_else(|| {
            villa::Error::unavailable("The editor has no hub link: the agent does not hear this.")
        })?;
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:agents-act", async move {
            let result = Arc::new(call.await);
            let got = Got::Did {
                os,
                id,
                undo,
                result,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("an act on an agent ends with the hub's answer");
        Ok(())
    }

    /// The hub did not do what the command ID asked: what was shown as done is not.
    pub(super) fn agents_refused(
        &mut self,
        os: u64,
        id: &'static str,
        undo: &Undo,
        why: &villa::Error,
    ) {
        let data = erindi::data(why);
        let data = data.and_then(|d| serde_json::from_value::<RefusalData>(d.clone()).ok());
        match undo {
            Undo::Nothing => {}
            Undo::Answer(key) => {
                // another one was first: the line says what it was
                if let Some(RefusalData::AlreadyAnswered { by, what }) = data {
                    let words = rows::outcome(by, what).to_owned();
                    if let Some(line) = self.team.gone.get_mut(&key.0) {
                        line.1 = words;
                    }
                    if let Some(sent) = self.team.sent.get_mut(key) {
                        *sent = rows::outcome(by, what);
                    }
                    self.team.revision += 1;
                    return;
                }
                self.team.sent.remove(key);
                self.team.gone.remove(&key.0);
            }
            Undo::Raise(card, limit) => {
                self.team.raised.remove(&(*card, *limit));
            }
        }
        self.team.revision += 1;
        self.command_failed_in(os, id, why);
    }

    /// The panel of window OS shows, and its list has the keys. In a narrow window it is the drawer.
    pub(super) fn show_agents(&mut self, os: u64) -> villa::Result<()> {
        if self.project_at(os).is_none() {
            return Err(invalid("No project is open: there are no agents."));
        }
        self.intent(os, |d, w| {
            d.side(w, Region::Right, Vis::Show, Origin::User)?;
            let right = FocusTarget::Region(Region::Right);
            d.focus(w, right, Origin::User).map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.team.chats.drop_past(os);
        if let Some(v) = self.team.views.get_mut(&os) {
            v.turn_to(Side::List);
        }
        self.docs.documents().want_list(os, &list::panel(os));
        Ok(())
    }

    /// `agent.toggle`: the panel of window OS hides or shows, and its agents go on either way. A narrow window opens
    /// and closes it as a drawer.
    pub(super) fn toggle_agents(&mut self, os: u64) -> villa::Result<()> {
        if self.project_at(os).is_none() {
            return Err(invalid("No project is open: there are no agents."));
        }
        let mut drawer = false;
        self.intent(os, |d, w| {
            if d.side_overlay(w) == Some(Region::Right) {
                return d.dismiss(w, None, Origin::User).map(|_| ());
            }
            drawer = d
                .fold(w)
                .is_some_and(|f| f.right == smidja::SideFold::Folded);
            if !drawer {
                d.side(w, Region::Right, Vis::Toggle, Origin::User)?;
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        if drawer {
            // the page of before shows: the drawer opens with no turn to the list
            self.intent(os, |d, w| {
                d.side(w, Region::Right, Vis::Show, Origin::User)?;
                let right = FocusTarget::Region(Region::Right);
                d.focus(w, right, Origin::User).map(|_| ())
            })
            .map_err(|r| villa::Error::refused(r.to_string()))?;
            self.docs.documents().want_list(os, &list::panel(os));
        }
        // a panel that hid gives its keys to the tile that the window's focus is at now
        if !self.agents_shown(os) {
            self.keys_follow_tile(os);
        }
        Ok(())
    }

    /// The agents that a window started or went on with, and that take a message now, are read there: while the keys of the
    /// window are still in the panel, or nowhere.
    pub(super) fn agents_expected(&mut self) {
        let here = |os: u64, s: &str| {
            let row = self.feed_at(os).and_then(|f| f.row(s));
            row.is_some_and(drafts::takes_text)
        };
        let all = self.team.expect.iter();
        let here: Vec<(u64, String)> = all
            .filter(|(os, s)| here(**os, s))
            .map(|(os, s)| (*os, s.clone()))
            .collect();
        for (os, session) in here {
            self.team.expect.remove(&os);
            let stays = self.keys_free(os, self.agents_have_keys(os));
            if !stays || !self.agents_shown(os) {
                continue;
            }
            match self.show_agent(os, &session) {
                Ok(()) => self.open_talk(os, &session),
                Err(e) => tracing::debug!("the conversation did not open: {e}"),
            }
        }
    }

    /// The letters of the agent that a link in window OS on the object ARG is about.
    fn sign_of(&self, os: u64, arg: Option<&AnyObj>) -> String {
        let place = self.chat_at(os, arg);
        let past = self.team.chats.past_in(os);
        if let Some(p) = past.filter(|_| place == Place::Dock(os)) {
            return p.kept.sign.clone();
        }
        let side = self.team.views.get(&os).map(|v| v.side);
        if place == Place::Dock(os) && side == Some(Side::New) {
            return self.start_sign(os).unwrap_or_default();
        }
        let row = self.session_at(place);
        let row = row.and_then(|s| self.team.row(&s));
        row.map(|r| r.sign.clone()).unwrap_or_default()
    }

    /// The panel of window OS shows with the agent SESSION selected.
    pub(crate) fn show_agent(&mut self, os: u64, session: &str) -> villa::Result<()> {
        self.show_agents(os)?;
        if let Some(v) = self.team.views.get_mut(&os) {
            v.choose(Pick::Agent(session.to_owned()));
        }
        self.sync_agents();
        Ok(())
    }

    /// The next agent after the selected one that needs the user is selected, with the keys in its question; with none in
    /// this project, the project that has one opens.
    fn next_needs(&mut self, os: u64) -> villa::Result<Changed> {
        let feed = self.feed_at(os);
        let lines = rows::in_order(feed.into_iter().flat_map(|f| f.rows()));
        let need: Vec<&str> = lines
            .iter()
            .filter(|l| l.group == Group::NeedYou)
            .map(|l| l.row.id.as_str())
            .collect();
        let shown = self.agents_shown(os);
        let pick = self.team.views.get(&os).and_then(|v| v.pick());
        let at = need
            .iter()
            .position(|id| matches!(pick, Some(Pick::Agent(p)) if p == id));
        let next = match at {
            // the user did not see it yet
            Some(at) if !shown => need.get(at),
            Some(at) => need.get((at + 1) % need.len()),
            None => need.first(),
        };
        let Some(next) = next.map(|id| (*id).to_owned()) else {
            return self.show_other(os);
        };
        self.show_agent(os, &next)?;
        self.keys_to_question(os);
        Ok(self.all_dirty())
    }

    /// The keys of window OS go to the question of its panel, when it shows one.
    pub(super) fn keys_to_question(&mut self, os: u64) {
        let asks = self.team.views.get(&os);
        if asks.is_some_and(|v| v.drawn.ask.0.is_some()) {
            self.docs.documents().want_list(os, &list::card(os));
        }
    }

    /// The other project that has the most agents that need the user opens in window OS, with the first of them selected.
    fn show_other(&mut self, os: u64) -> villa::Result<Changed> {
        let others = self.feed_at(os).map(|f| f.others());
        let other = others.and_then(|o| o.first().map(|o| o.folder.clone()));
        let Some(folder) = other else {
            return Err(invalid("No agent needs you."));
        };
        let out = self.open_path(os, Path::new(&folder));
        let look = self.opens.look_of(os);
        self.team.hurry = look.map(|look| Hurry {
            os,
            look,
            root: None,
        });
        Ok(out)
    }

    /// The open LOOK of window OS is answered: ROOT is the project that it opened, none when it failed. Whether a question
    /// of that project comes, so that the keys wait for it.
    pub(crate) fn hurry_answered(&mut self, os: u64, look: u64, root: Option<&Path>) -> bool {
        let Some(h) = self.team.hurry.as_mut() else {
            return false;
        };
        if h.os != os || h.look != look {
            return false;
        }
        match root {
            Some(root) => h.root = Some(root.to_path_buf()),
            None => self.team.hurry = None,
        }
        root.is_some()
    }

    /// Window OS does not go to the agent that needs the user: the open was cancelled, or another took its place.
    pub(crate) fn hurry_over(&mut self, os: u64) {
        self.team.hurry.take_if(|h| h.os == os);
    }

    /// The rows of a project are here. When it is the one that [`App::show_other`] opened, the first agent of it that needs
    /// the user is selected; its question takes the keys only when they are free for it.
    pub(super) fn agents_hurry(&mut self) {
        let came = self.team.hurry.as_ref().is_some_and(|h| {
            let shown = self.feed_at(h.os).map(|f| f.root());
            h.root.is_some() && h.root.as_deref() == shown
        });
        let Some(Hurry { os, .. }) = self.team.hurry.take_if(|_| came) else {
            return;
        };
        self.sync_agents();
        let feed = self.feed_at(os);
        let lines = rows::in_order(feed.into_iter().flat_map(|f| f.rows()));
        let first = lines.iter().find(|l| l.group == Group::NeedYou);
        let Some(next) = first.map(|l| l.row.id.clone()) else {
            return;
        };
        if !self.keys_free(os, self.agents_have_keys(os)) {
            if let Some(v) = self.team.views.get_mut(&os) {
                v.choose(Pick::Agent(next));
            }
            self.sync_agents();
        } else if let Err(e) = self.show_agent(os, &next) {
            tracing::debug!("the agent that needed the user does not show: {e}");
        } else {
            self.keys_to_question(os);
        }
    }

    /// How an agent of another program comes into this list, with its command to copy.
    fn say_connect(&mut self) {
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Info,
            title: "Connect an agent that you use".to_owned(),
            text: format!(
                "Run this command in a terminal, and choose the agent there:\n{}",
                list::SETUP
            ),
            actions: vec![Action {
                id: "agent.copy-setup".to_owned(),
                label: "Copy the command".to_owned(),
            }],
            key: Some(DedupTag("agents:connect".to_owned())),
            ..Notice::default()
        });
    }

    /// The card of the question of the selected agent shows the values that it leaves out, or hides them again.
    fn toggle_ask_values(&mut self, os: u64) -> villa::Result<()> {
        let row = self.agent_of(os, None)?;
        let key = self.team.asked(&row).next().map(|a| super::key_of(&row, a));
        if let Some(v) = self.team.views.get_mut(&os) {
            v.opened = if v.opened == key { None } else { key };
            v.dirty = true;
        }
        Ok(())
    }

    /// The question over the panel of window OS closes, and the panel has the keys.
    fn close_question(&mut self, os: u64) -> Option<Open> {
        let v = self.team.views.get_mut(&os)?;
        let open = v.dialog.take()?;
        v.dirty = true;
        self.agents_home(os);
        Some(open)
    }

    /// The question OPEN stands over the panel of window OS, which the user just asked for. Its safe button takes the keys.
    pub(super) fn open_question(&mut self, os: u64, open: Open) {
        if let Some(v) = self.team.views.get_mut(&os) {
            (v.dialog, v.dirty) = (Some(open), true);
            self.docs.documents().clear_focus(os);
        }
    }

    /// [`App::open_question`] for a question that comes with an answer of the hub: it takes the keys only when they are
    /// free for it.
    pub(super) fn open_late_question(&mut self, os: u64, open: Open) {
        if self.keys_free(os, self.agents_have_keys(os)) {
            self.open_question(os, open);
        } else if let Some(v) = self.team.views.get_mut(&os) {
            (v.dialog, v.dirty) = (Some(open), true);
        }
    }

    /// The chat of NAME did not end: the user was elsewhere when the hub said that something runs in it.
    fn say_not_ended(&mut self, session: &str, name: &str) {
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Warning,
            title: format!("The chat of {name} did not end"),
            text: format!("The chat of {name} did not end: something still runs in it."),
            actions: vec![Action {
                id: format!("{SHOW_AGENT}{session}"),
                label: "Show".to_owned(),
            }],
            key: Some(DedupTag(format!("agents:not-ended:{session}"))),
            ..Notice::default()
        });
    }

    /// The chat of ROW ends: at once when nothing runs in it. The hub says what does.
    fn end_agent(&self, os: u64, row: &AgentRow) -> villa::Result<()> {
        if matches!(row.life, RowLife::Ended { .. }) {
            return Err(invalid("This chat ended already."));
        }
        let link = self.link.as_ref();
        let link = link.ok_or_else(|| villa::Error::unavailable("The editor has no hub link."))?;
        let params = json!({ "id": row.id, "limit": 1 });
        let call = link
            .hub()
            .call::<_, Transcript>("agents/get", &params, DEADLINE);
        let (link, session) = (link.clone(), row.id.clone());
        let pool = link.pool().clone();
        pool.spawn("app:agents-runs", async move {
            // an agent that does not say what runs has nothing to name
            let runs = call.await.map(|t| t.session.background.unwrap_or_default());
            let result = Arc::new(runs);
            let got = Got::Runs {
                os,
                session,
                result,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a read of what runs in a chat ends with the hub's answer");
        Ok(())
    }

    /// ITEMS run with the chat of SESSION, which window OS wants to end: the user is asked when it would stop something.
    pub(crate) fn ask_before_end(&mut self, os: u64, session: &str, items: &[BackgroundItem]) {
        let now = self.agents_now();
        let row = self.team.row(session);
        let Some(row) = row.filter(|r| !matches!(r.life, RowLife::Ended { .. })) else {
            return;
        };
        let since = |at: f64| {
            let s = (now - at).max(0.0) as u64;
            format!("{}:{:02}", s / 60, s % 60)
        };
        let mut runs = Vec::new();
        for i in items.iter().filter(|i| i.end.is_none()) {
            let what = rows::plain(&i.description);
            let (icon, words) = match i.kind {
                BackgroundKind::Terminal => ("terminal", what),
                BackgroundKind::ToolCall => ("play", what),
                BackgroundKind::Subagent => ("bot", format!("Subagent: {what}")),
            };
            runs.push(Item {
                icon,
                words,
                time: since(i.started_ms as f64 / 1000.0),
            });
        }
        // the row over the question says what the turn does: it is named here only when nothing else runs
        if runs.is_empty() && row.working {
            runs.push(Item {
                icon: "play",
                words: match rows::row_state(row) {
                    state @ RowState::Works { .. } => rows::sentence(&state, None),
                    _ => "Working".to_owned(),
                },
                time: since(row.since),
            });
        }
        // the question is only where the user sees whose it is
        let picked = self.team.views.get(&os).and_then(|v| v.pick());
        let there = picked == Some(&Pick::Agent(session.to_owned())) && self.agents_shown(os);
        if !runs.is_empty() {
            let (session, name) = (session.to_owned(), row.name.clone());
            if there {
                let open = Open::End {
                    session,
                    name,
                    items: runs,
                };
                self.open_late_question(os, open);
            } else {
                self.say_not_ended(&session, &name);
            }
            return;
        }
        let by_id = json!({ "id": session });
        if let Err(e) = self.ask_hub(os, "agent.end", "agents/kill", by_id, Undo::Nothing) {
            self.command_failed_in(os, "agent.end", &e);
        }
    }

    /// The user is asked before the budget of ROW is raised.
    fn ask_raise(&mut self, os: u64, row: &AgentRow) -> villa::Result<()> {
        let limit = limit_of(row).filter(|l| !self.team.is_raised(l));
        let limit = limit.ok_or_else(|| invalid("This agent waits for no budget."))?;
        let open = Open::Raise {
            session: row.id.clone(),
            limit: limit.clone(),
        };
        self.open_question(os, open);
        Ok(())
    }

    /// Yes to [`App::ask_raise`]: the limit that the question named is raised, once, whatever the number of clicks and
    /// windows. The hub raises it only when it is that one still.
    fn raise(&mut self, os: u64) -> villa::Result<()> {
        let Some(Open::Raise { limit, .. }) = self.close_question(os) else {
            return Ok(());
        };
        let key = (limit.card, limit.limit.to_bits());
        if !self.team.raised.insert(key) {
            return Ok(());
        }
        self.team.revision += 1;
        let params = json!({
            "card": limit.card,
            "seen": limit.limit,
            "limit": rows::raised(limit.limit),
            "resume": true,
        });
        let undo = Undo::Raise(key.0, key.1);
        let asked = self.ask_hub(os, "agent.raise-budget", "budget/raise", params, undo);
        if asked.is_err() {
            self.team.raised.remove(&key);
        }
        asked
    }

    /// The answer of the command ID, or of the button ARG, to the question of ROW. It is for the question that the user
    /// saw: a key from before the card was drawn, or a click on a card that changed in between, answers nothing, and
    /// a held key never does.
    pub(super) fn answer(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
        row: &AgentRow,
    ) -> villa::Result<()> {
        let Some(ask) = self.team.asked(row).next().cloned() else {
            return Ok(());
        };
        let key = super::key_of(row, &ask);
        let seen = match &self.team.press {
            Some(p) if p.held => return Ok(()),
            Some(p) => p.seen.clone(),
            None => self.agents_seen(os),
        };
        if seen.as_ref() != Some(&key) {
            return Ok(());
        }
        // a key that answers waits until the card is seen
        let shown = self.windows.get(&os).and_then(|w| w.ask_seen_at);
        let view = self.team.views.get(&os);
        let young = view
            .and_then(|v| v.asked.as_ref())
            .is_some_and(|a| a.young(shown));
        if self.team.press.is_some() && young && id != "agent.deny" {
            return Ok(());
        }
        let answers = rows::answers(&ask);
        let picked = match arg {
            Some(it) => {
                let v = self.team.views.get(&os);
                v.and_then(|v| v.option_of(it))
                    .and_then(|at| answers.get(at))
            }
            None => answers.iter().find(|a| a.command == id),
        };
        let Some(picked) = picked else {
            return Ok(());
        };
        let kind = ask.options.iter().find(|o| o.id == picked.option);
        let words = rows::answered(kind.map_or("", |o| o.kind.as_str()));
        let params = json!({
            "id": row.id,
            "request": ask.id,
            "option": picked.option,
        });
        let id = picked.command;
        self.ask_hub(
            os,
            id,
            "agents/permission",
            params,
            Undo::Answer(key.clone()),
        )?;
        self.team.sent.insert(key, words);
        self.team
            .gone
            .insert(row.id.clone(), (row.turn, words.to_owned()));
        self.team.revision += 1;
        // the next question gets no key by itself
        self.agents_home(os);
        Ok(())
    }

    /// Whether the keys of window OS are in its panel.
    pub fn agents_have_keys(&self, os: u64) -> bool {
        if self.palette.at.is_some() || !self.agents_shown(os) {
            return false;
        }
        // a conversation in a tab is no part of the panel
        if matches!(self.chat_with_keys(os), Some(Place::Tab(_))) {
            return false;
        }
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        tag.is_some_and(|t| t.starts_with("agents"))
            || docs
                .focus_press(os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("agent."))
    }

    /// Whether the question of window OS's panel has the keys: `Ctrl Enter` and `Esc` answer it.
    pub fn agents_ask_has_keys(&self, os: u64) -> bool {
        self.agents_have_keys(os) && self.agents_in_card(os)
    }

    /// The boxes of the panel over window OS, and of its question; none while it does not show (a test reads them).
    pub fn agents_boxes(&self, os: u64) -> Vec<mynd::BoxFact> {
        let docs = self.docs.docs();
        let mut tags = self.talk_tags(os);
        tags.extend([list::whole(os), list::dialog(os)]);
        let roots = tags
            .iter()
            .filter_map(|tag| docs.tagged(os, tag).into_iter().next());
        roots.flat_map(|b| docs.boxes(b)).collect()
    }

    /// Whether a wait for the next minute runs, as a row shows its time (a test reads it).
    pub fn agents_wait_for_a_minute(&self) -> bool {
        self.team.minute.is_some()
    }

    /// The key EV in window OS, when its keys are in the panel; none when the panel does nothing of its own with it.
    pub(crate) fn agents_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if let Some(did) = self.early_key(b, os, ev) {
            return Some(did);
        }
        if let Some(tab @ Place::Tab(_)) = self.chat_with_keys(os) {
            return self.chat_key(b, os, tab, ev);
        }
        if !self.agents_have_keys(os) {
            return None;
        }
        // a key before this one in the same turn may have moved the selection
        self.sync_agents();
        let held = self.team.press.as_ref().is_some_and(|p| p.held);
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let named = match ev.key {
            KeyCode::Named(n) if plain && !ev.shift => Some(n),
            _ => None,
        };
        let v = self.team.views.get(&os)?;
        let (dialog, side) = (v.dialog.is_some(), v.side);
        if !dialog && let Some(did) = self.chat_key(b, os, Place::Dock(os), ev) {
            return Some(did);
        }
        if !dialog && !self.team.chats.reads(os) {
            match side {
                Side::List => {}
                Side::New => return self.start_key(b, os, ev),
                Side::Earlier => return self.shelf_key(b, os, ev),
                Side::Outside if named == Some(Named::Escape) => {
                    return Some(self.agents_do(os, "agent.back"));
                }
                Side::Outside => {}
            }
        }
        let answers = matches!(ev.key, KeyCode::Named(Named::Enter | Named::Escape));
        if held && answers {
            return Some(Changed::Nothing);
        }
        if dialog {
            return self.dialog_key(os, ev);
        }
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        let in_list = tag.is_some_and(|t| *t == list::panel(os));
        let in_card = self.agents_in_card(os);
        match named {
            Some(Named::Enter) if in_list => {
                if let Some(v) = self.team.views.get_mut(&os)
                    && let Some(Pick::Heading(group)) = v.pick().cloned()
                {
                    v.toggle(group);
                    self.sync_agents();
                    return Some(self.all_dirty());
                }
                return Some(self.agents_do(os, "agent.open"));
            }
            // the lines of the question are only read
            Some(Named::Enter) if tag.is_some_and(|t| *t == list::card(os)) => {
                return Some(Changed::Nothing);
            }
            // from a button of the card too
            Some(Named::PageDown) if in_card => {
                return Some(self.agents_do(os, "agent.show-more"));
            }
            Some(Named::Escape) if !in_card && self.team.chats.reads(os) => {
                return Some(self.agents_do(os, "agent.back"));
            }
            Some(Named::Escape) if !in_card && self.docs.drawer_root(os).is_some() => {
                return Some(self.close_agents_drawer(os));
            }
            Some(Named::Escape) if in_card => {
                let v = self.team.views.get(&os);
                // Esc is the card's: it denies, or it goes back from the open choice
                let cards = v
                    .and_then(|v| v.drawn.ask.0.as_ref())
                    .is_some_and(|c| c.keys.iter().any(|(_, w)| w == "deny" || w == "back"));
                if !cards {
                    self.agents_home(os);
                    return Some(self.all_dirty());
                }
            }
            Some(Named::Escape) => return Some(Changed::Nothing),
            _ => {}
        }
        self.run_chord(b, os, ev)
    }

    /// The key EV while a question stands over the panel of window OS: it is for the question's buttons only.
    fn dialog_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        let back = match ev.key {
            // the button that has the keys, once a frame showed that it has them
            KeyCode::Named(Named::Enter) => return None,
            KeyCode::Named(Named::Escape) => return Some(self.agents_do(os, "agent.dialog-no")),
            KeyCode::Named(Named::Tab) => ev.shift,
            KeyCode::Named(Named::Left) => true,
            KeyCode::Named(Named::Right) => false,
            _ => return Some(Changed::Nothing),
        };
        let buttons: Vec<_> = {
            let docs = self.docs.docs();
            let tagged = docs.tagged(os, &list::dialog(os));
            tagged.into_iter().filter(|b| docs.focusable(*b)).collect()
        };
        let docs = self.docs.documents();
        let at = docs.focused(os);
        let at = at.and_then(|f| buttons.iter().position(|b| *b == f));
        let n = buttons.len();
        let next = match at {
            Some(at) if back => (at + n - 1) % n,
            Some(at) => (at + 1) % n,
            None => 0,
        };
        if let Some(b) = buttons.get(next) {
            docs.set_focus(os, *b);
        }
        Some(self.all_dirty())
    }

    /// The command ID from a key or a click in the panel of window OS; one that did not run is a notice.
    pub(crate) fn agents_do(&mut self, os: u64, id: &str) -> Changed {
        self.agents_press(os, id, None)
    }

    /// [`App::agents_command`] from a click on the object ARG.
    pub(crate) fn agents_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        self.agents_command(os, id, arg)
            .unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The drawer over window OS closes, and the keys go back to where they were.
    pub(crate) fn close_agents_drawer(&mut self, os: u64) -> Changed {
        if let Err(r) = self.intent(os, |d, w| d.dismiss(w, None, Origin::User).map(|_| ())) {
            tracing::debug!("the drawer did not close: {r}");
        }
        self.all_dirty()
    }

    /// A click at AT in window OS that is on nothing of what stands over the panel closes that; whether it did.
    pub(crate) fn agents_click_outside(&mut self, os: u64, at: (Lp, Lp)) -> Option<Changed> {
        // what the message tells goes with a click beside it, which does what it does
        let tells = self.open_names(os);
        let docs = self.docs.docs();
        let hit = docs.hit(os, at);
        let on = |tag: &String| {
            let mut blocks = hit.iter().flat_map(|h| &h.blocks);
            blocks.any(|b| docs.tag(*b) == Some(tag))
        };
        if !tells.is_empty() && !tells.iter().any(on) {
            self.close_names(os);
        }
        let docs = self.docs.docs();
        let hit = docs.hit(os, at);
        if hit.is_none() && self.docs.drawer_root(os).is_some() {
            return Some(self.close_agents_drawer(os));
        }
        self.team.views.get(&os)?.dialog.as_ref()?;
        let tag = list::dialog(os);
        let on = hit.is_some_and(|h| h.blocks.iter().any(|b| docs.tag(*b) == Some(&tag)));
        if on {
            return None;
        }
        // the question stays until it is answered, and what is under it in the panel gets no click
        self.agents_ask_at(os, at).then_some(Changed::Nothing)
    }

    /// A question stands over the panel of window OS: nothing under it takes a click.
    pub(crate) fn agents_ask_over(&self, os: u64) -> bool {
        let v = self.team.views.get(&os);
        v.is_some_and(|v| v.dialog.is_some())
    }
}

macro_rules! agent_command {
    ($id:literal, $title:literal, $doc:literal, $exposure:ident $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::$exposure,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "agents": $id })),
        }
    };
}

agent_command!(
    "agent.focus",
    "Go to the agents",
    "Show the agents of this project and give their list the keys. In a narrow window they come in a drawer over the file.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 1, 1)
);
agent_command!(
    "agent.toggle",
    "Show or hide the agents panel",
    "Hide the panel of the agents, or show it. The agents go on, and what you typed there stays.",
    Palette,
    bod::Group::at(bod::Menu::View, 1, 11)
);
agent_command!(
    "agent.close-drawer",
    "Close the agents",
    "Close the drawer that shows the agents over the file in a narrow window. The keys go back to where they were.",
    KeyOnly
);
agent_command!(
    "agent.new",
    "New agent",
    "Start an agent in this project: choose the agent and its folder, and write what it must do first.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 1, 2).short("New agent\u{2026}")
);
agent_command!(
    "agent.earlier",
    "Earlier conversations",
    "Show the conversations that ended, of drgnx, Claude Code and Codex: read one, go on with it, or delete it.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 3, 1)
);
agent_command!(
    "agent.delete-conversation",
    "Delete the conversation",
    "Delete the selected earlier conversation that drgnx saved. You are asked first.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 3, 2).short("Delete the conversation\u{2026}")
);
agent_command!(
    "agent.delete-all-conversations",
    "Delete all conversations",
    "Delete all earlier conversations that drgnx saved, or those of this project. You are asked first, with their number.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 3, 3).short("Delete all conversations\u{2026}")
);
agent_command!(
    "agent.start",
    "Start the agent",
    "Start the agent that the form says. While it starts, another press does nothing.",
    KeyOnly
);
agent_command!(
    "agent.pick-agent",
    "Choose the agent",
    "Show the agents that can start.",
    KeyOnly
);
agent_command!(
    "agent.pick-folder",
    "Choose the folder",
    "Show the folders of the project that a new agent can work in.",
    KeyOnly
);
agent_command!(
    "agent.read-agents",
    "Read the agents that can start again",
    "Ask the hub again which agents can start here.",
    KeyOnly
);
agent_command!(
    "agent.open-earlier",
    "Read the earlier conversation",
    "Read the earlier conversation that was clicked, or the selected one.",
    KeyOnly
);
agent_command!(
    "agent.more-earlier",
    "Show more conversations",
    "Read more of the conversations of Claude Code and Codex.",
    KeyOnly
);
agent_command!(
    "agent.read-earlier",
    "Read the conversations again",
    "Ask the hub again for the earlier conversations.",
    KeyOnly
);
agent_command!(
    "agent.go-on",
    "Go on with the conversation",
    "Start the agent of an ended conversation again, with all that was said in it.",
    KeyOnly
);
agent_command!(
    "agent.new-here",
    "New agent in this folder",
    "Open the form of a new agent with the folder of the agent whose page shows.",
    KeyOnly
);
agent_command!(
    "agent.how-to-sign-in",
    "How to sign in",
    "Open the page of the guide that says how you sign in to the agent.",
    KeyOnly
);
agent_command!(
    "agent.how-to-install",
    "How to install it",
    "Open the page of the guide that says how the agent comes to this machine.",
    KeyOnly
);
agent_command!(
    "agent.delete-yes",
    "Delete it",
    "Say yes to the question before a conversation is deleted.",
    KeyOnly
);
agent_command!(
    "agent.go-on-yes",
    "Go on",
    "Say yes to the question which service reads a conversation that goes on.",
    KeyOnly
);
agent_command!(
    "agent.delete-here",
    "Delete those of this project",
    "Say yes to the question before all conversations are deleted, for this project only.",
    KeyOnly
);
agent_command!(
    "agent.delete-all",
    "Delete all of them",
    "Say yes to the question before all conversations are deleted, for all projects.",
    KeyOnly
);
agent_command!(
    "agent.next-needs-you",
    "Go to the next agent that needs you",
    "Select the next agent that needs you and give its question the keys. When none in this project does, the project of one that does opens.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 1, 3)
);
agent_command!(
    "agent.open",
    "Read the conversation of the agent",
    "Open the conversation of the selected agent in the panel, with the keys in its field.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 1).short("Read the conversation")
);
agent_command!(
    "agent.back",
    "Go back to the agents",
    "Close the conversation in the panel and show the list of agents. What you wrote in the field stays.",
    KeyOnly
);
agent_command!(
    "agent.open-tab",
    "Open the conversation in a tab",
    "Open the conversation of the selected agent in a tab beside your files.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 2)
);
agent_command!(
    "agent.send",
    "Send the message",
    "Send what is in the field to the agent. While the agent works, the message waits for its turn.",
    KeyOnly
);
agent_command!(
    "agent.mention",
    "Name a file in the message",
    "Choose a file of the project and write its path in the message to the agent. A private file is refused.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 3).short("Name a file in the message\u{2026}")
);
agent_command!(
    "agent.queue-edit",
    "Take the waiting message back",
    "Take the first message that waits for its turn back into the field.",
    KeyOnly
);
agent_command!(
    "agent.queue-drop",
    "Do not send the waiting message",
    "Take the first message that waits for its turn away.",
    KeyOnly
);
agent_command!(
    "agent.to-end",
    "Go to the end of the conversation",
    "Go to the newest text of the conversation, and follow it from there.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 4)
);
agent_command!(
    "agent.step",
    "Show what the agent did in the step",
    "Show or hide what is inside the step that was clicked: its files, its output or its changes.",
    KeyOnly
);
agent_command!(
    "agent.step-more",
    "Show more of the step",
    "Read the next part of what is inside the step.",
    KeyOnly
);
agent_command!(
    "agent.open-file",
    "Open the file of the step",
    "Open the file that the agent changed in the step that was clicked.",
    KeyOnly
);
agent_command!(
    "agent.read-again",
    "Read the conversation again",
    "Ask the hub again for the part of the conversation that was not read.",
    KeyOnly
);
agent_command!(
    "agent.show-question",
    "Show the question of the agent",
    "Show the panel with the question of the agent whose conversation is in the tab.",
    KeyOnly
);
agent_command!(
    "agent.copy-draft",
    "Copy the message that was not sent",
    "Put the text of a message on the clipboard whose conversation is gone.",
    KeyOnly
);
agent_command!(
    "agent.review",
    "Review the agent\u{2019}s changes",
    "Open the review of what the selected agent changed: look at each file, and keep or undo each change.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 2, 5).short("Review its changes")
);
agent_command!(
    "agent.undo-turn",
    "Undo the turn",
    "Open the card that shows what an undo of this turn does.",
    KeyOnly
);
agent_command!(
    "agent.show-undo",
    "Show the undo of the turn",
    "Open the card of the undo that the line of the turn names.",
    KeyOnly
);
agent_command!(
    "agent.take-back",
    "Take the undo of the turn back",
    "Put the text that the undo of this turn took away into the files again. When later changes stand on it, you are asked first.",
    KeyOnly
);
agent_command!(
    "agent.told",
    "Show what the agent hears of the undo",
    "Show the names of the files that the next message to the agent names.",
    KeyOnly
);
agent_command!(
    "agent.untell",
    "Do not tell the agent of the undo",
    "The next message to the agent does not say what you undid until now.",
    KeyOnly
);
agent_command!(
    "agent.stop",
    "Stop the agent",
    "Stop what the selected agent does now. The chat stays, and the next message goes on with it.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 1, 4)
);
agent_command!(
    "agent.resume",
    "Start the agent again",
    "Start the program of the selected agent again, with the same chat.",
    Palette
);
agent_command!(
    "agent.end",
    "End the chat",
    "End the chat of the selected agent. When something still runs in it, you are asked first.",
    Palette
);
agent_command!(
    "agent.forget",
    "Remove the agent from the list",
    "Take the row of an agent that ended out of the list. Its conversation stays.",
    Palette
);
agent_command!(
    "agent.take-over",
    "Take over from the agent",
    "The selected agent stops after its step, and you work in its folder until you give the work back.",
    Palette
);
agent_command!(
    "agent.give-back",
    "Give the work back to the agent",
    "The selected agent goes on, and gets your changes first.",
    Palette
);
agent_command!(
    "agent.raise-budget",
    "Raise the budget of the agent",
    "Ask to raise the limit that the selected agent waits for to two times its value.",
    Palette
);
agent_command!(
    "agent.allow-once",
    "Allow once",
    "Allow what the agent asks for, this time. Only while the question has the keys.",
    KeyOnly
);
agent_command!(
    "agent.allow-chat",
    "Allow in this chat",
    "Allow what the agent asks for, and the same again in this chat.",
    KeyOnly
);
agent_command!(
    "agent.allow-again",
    "Allow again…",
    "Open the choice of what to allow from now on. Nothing is allowed yet.",
    KeyOnly
);
agent_command!(
    "agent.again-yes",
    "Allow what is chosen",
    "Allow what the open choice says.",
    KeyOnly
);
agent_command!(
    "agent.again-back",
    "Back",
    "Close the choice. Nothing is denied.",
    KeyOnly
);
agent_command!(
    "agent.again-chat",
    "In this chat",
    "Choose this chat in the open choice.",
    KeyOnly
);
agent_command!(
    "agent.again-project",
    "In this project",
    "Choose the project in the open choice.",
    KeyOnly
);
agent_command!(
    "agent.rule-wide",
    "All of these",
    "The rule of the project covers all that the card says.",
    KeyOnly
);
agent_command!(
    "agent.rule-exact",
    "Only this command",
    "The rule of the project covers only this command.",
    KeyOnly
);
agent_command!(
    "agent.rule-history",
    "Show the commands",
    "Show which of your answers of the last 7 days the rule of the project would have given.",
    KeyOnly
);
agent_command!(
    "agent.rules",
    "Allowed without a question",
    "Show what agents of this project may do without a question, try a command, and change the list.",
    Palette,
    bod::Group::at(bod::Menu::Agents, 3, 4).short("Allowed without a question\u{2026}")
);
agent_command!(
    "agent.rule-place-0",
    "The first place",
    "The rule of the project covers the first place of the card.",
    KeyOnly
);
agent_command!(
    "agent.rule-place-1",
    "The second place",
    "The rule of the project covers the second place of the card.",
    KeyOnly
);
agent_command!(
    "agent.rule-place-2",
    "The third place",
    "The rule of the project covers the third place of the card.",
    KeyOnly
);
agent_command!(
    "agent.deny",
    "Deny",
    "Do not allow what the agent asks for. Only while the question has the keys.",
    KeyOnly
);
agent_command!(
    "agent.answer",
    "Answer the agent",
    "Give the answer of the button that was clicked: one that the agent itself offers.",
    KeyOnly
);
agent_command!(
    "agent.show-more",
    "Show more of what the agent asks for",
    "Go on in a command that is longer than the card of the question. Only while the question shows.",
    KeyOnly
);
agent_command!(
    "agent.ask-values",
    "Show the values that the card leaves out",
    "Add to the card of the question the values of the request that it does not show, or hide them again.",
    KeyOnly
);
agent_command!(
    "agent.values-more",
    "Show more of the other values",
    "Go on in the values that the card of the question left out, when they are longer than their room.",
    KeyOnly
);
agent_command!(
    "agent.select",
    "Select the agent",
    "Select the agent whose row was clicked.",
    KeyOnly
);
agent_command!(
    "agent.group",
    "Open or close the group",
    "Show or hide the agents under the heading that was clicked.",
    KeyOnly
);
agent_command!(
    "agent.show-project",
    "Show the project whose agent needs you",
    "Open the project that the line below the agents names, and select the agent there that needs you.",
    KeyOnly
);
agent_command!(
    "agent.end-yes",
    "Stop them and end",
    "Say yes to the question before a chat ends in which something still runs.",
    KeyOnly
);
agent_command!(
    "agent.raise-yes",
    "Raise the budget",
    "Say yes to the question before a budget is raised.",
    KeyOnly
);
agent_command!(
    "agent.dialog-no",
    "Change nothing",
    "Say no to the question over the agents.",
    KeyOnly
);
agent_command!(
    "agent.start-hub",
    "Start the hub",
    "Connect to the hub again at once, and start it when it does not run.",
    KeyOnly
);
agent_command!(
    "agent.connect",
    "Connect an agent that you use",
    "Say how an agent that runs in its own program comes into the list.",
    KeyOnly,
    bod::Group::at(bod::Menu::Agents, 4, 1).short("Connect an agent\u{2026}")
);
agent_command!(
    "agent.copy-setup",
    "Copy the command that connects an agent",
    "Put `drgnx agents setup` on the clipboard.",
    KeyOnly
);
