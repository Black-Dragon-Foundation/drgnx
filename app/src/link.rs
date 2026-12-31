//! The editor's end of the hub link: `erindi`'s [`Hub`](erindi::Hub), the work pool its tasks run on, and the inbox its
//! events reach the UI thread by. Nothing here waits: a call is queued and answered by a task of the pool, and a task
//! tells the UI thread by a [`Msg`].

use crate::inbox::Post;
use erindi::Hub;
use std::sync::Arc;

/// What the link's tasks tell the UI thread. Each message only says what to read again; the state itself is read from
/// its owner (the settings, the index's status), never carried here.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// A task of the Agents panel has something (`app::agents`): what changed, the rows, or what an act came to.
    Agents(Box<crate::agents::Told>),
    /// A picture of a page was read, or its file changed (`app::markdown::pictures`).
    Pictures,
    /// What a call of the page of the rules told.
    Rules(Box<crate::rules::Told>),
    /// What the hub said of the editor's terminals (`app::terminal`).
    Term(Box<crate::terminal::TermMsg>),
    /// What the hub said to Source Control (`app::scm`).
    Scm(Box<(std::path::PathBuf, crate::scm::ScmMsg)>),
    /// What the hub said to Run and Debug (`app::debug`).
    Debug(Box<(std::path::PathBuf, crate::debug::DebugMsg)>),
    /// What the hub said of the extensions (`app::extensions`).
    Extensions(Box<crate::extensions::ExtMsg>),
    /// What the hub answered to a settings page.
    SettingsPage(Box<crate::settings::view::Told>),
    /// What a call of the Work view told.
    Work(Box<crate::work::Told>),
    /// What a call of the cards' page told.
    Cards(Box<crate::cards::Told>),
    /// The render plan's cost model was read or calibrated (`App::start_render_model`): the run loop gives it to the plan.
    Model(Box<glitnir::plan::CostModel>),
    /// A thread read a file or the grammars, or a parse ended (`app::pane`): the UI thread takes it and draws again.
    Pane,
    /// Another start of the editor called this one (`app::single`): the turn does what it asks.
    Called,
    /// The last work that held a token of the start ended (`app::restore`): what it read did no harm.
    Proved(crate::restore::Of),
    /// Something changed where the folder of a window's project was, which is not there (`app::restore`).
    Folder(u64, std::path::PathBuf),
    /// The settings changed (a bus change of `settings`, or a write that could not be saved): read them again.
    Settings,
    /// The open project's index was read (`app::index`): the UI thread's `Held` decides if the read is the newer one.
    Index(Box<crate::index::View>),
    /// A save on the work pool finished (`mynd::Documents::on_save_done`): the UI thread lands its result.
    Saved,
    /// A journal cannot be written, or can be again (`skjal::SeqSpace::on_trouble`): the texts say which.
    Trouble,
    /// The journals were read when the project at ROOT opened (`app::unsaved`): what they keep of its files.
    Unsaved {
        root: std::path::PathBuf,
        found: skjal::Kept,
    },
    /// The hub said which files are private (`app::private`): their journals keep nothing of what is saved.
    Private(Box<crate::private::Answered>),
    /// The hub's word on the file of this document, whose text a choice is about to take (`app::strip`).
    Loses(skra::DocId, Option<runstav::methods::files::Privacy>),
    /// The file PATH is closed, and its journal, which has more than it needs, is let go.
    Closed(std::path::PathBuf),
    /// The journal of an open text was cleaned (`app::private`), and this is what its folder has now.
    Probed(skra::DocId, Option<skra::Probe>),
    /// The hub said which files are private whose text was copied (`app::clipboard::copies`).
    Copied(Box<crate::private::Answered>),
    /// The read of this number of what another program has on the clipboard ended (`app::clipboard::copies`).
    Offered(u64),
    /// The read of the clipboard for the paste of this number ended (`app::paste`): the paste has the text, or why not.
    Pasted(u64),
    /// The look of this number through a large file ended (`app::matches`).
    Matched(u64),
    /// The look of this number for the words of a completion list ended (`app::complete`).
    Words(u64),
    /// A language server answered the question of this number (`app::complete`).
    ServerWords(u64),
    /// The same of the question for the signature of a call.
    ServerSignature(u64),
    /// The hub answered the question for AI text with this number.
    AiText(u64),
    /// The hub said what is so of the model of the AI text; none: it did not answer.
    AiModel(Box<Option<runstav::methods::search::TextModelAnswer>>),
    /// The hub answered the question of this number about the code (`app::code`).
    Code(u64),
    /// An answer about the colours of a file came ([`crate::closed_colours`]); the turn takes it.
    Colours,
    /// A language server reported problems by itself (a bus change of `diagnostics`).
    Problems,
    /// The look of this number for a find card ended (`app::find`).
    Found(u64),
    /// The log of the clipboard's pieces answered (`app::clipboard`): the list has what it says now.
    Pieces,
    /// A thread of a Clipboard view has its rows or its text (`app::clipboard::view`).
    Clipboard,
    /// The list of notices changed, on any thread (`tidindi::Notices::waking`): the run loop wakes, and `App::due` says which
    /// windows draw.
    Notice,
    /// The link's state changed (`erindi::Hub::watch_state`): the UI thread reads it again.
    Hub,
    /// The hub listed a folder of the Explorer (`app::explorer`): the UI thread's Explorer takes the answer.
    Listed(Box<crate::explorer::Told>),
    /// The bus store `explorer` says these folders changed: each that is listed is listed again.
    Folders(Vec<String>),
    /// The bus store `explorer` could not say what changed: every listed folder is listed again.
    FoldersResync,
    /// The hub ranked the files of quick open (`app::quick`).
    /// The bus store `packs` says that a pack changed (`app::packs`): the grammars and the rows are read again.
    Packs,
    /// The hub's rows of the packs, of the read of this number.
    PackRows(u64, Box<Vec<runstav::methods::packs::PackRow>>),
    /// The value of `packs.do-not-ask` for the project at this folder (empty: no project), of the read of this number.
    Refused(u64, std::path::PathBuf, Box<serde_json::Value>),
    /// The tab size of the project at this folder (`app::project_values`).
    ProjectTab(std::path::PathBuf, Box<serde_json::Value>),
    Files(Box<crate::quick::Told>),
    /// The hub's status was read once the link was ready (`app::embedder`): the embedder it names, none when it names none.
    Embedder(Box<Option<runstav::methods::hub::EmbedderStatus>>),
    /// The thread of a look ended (`app::looks`), with or without an answer.
    LookEnded(u64),
    /// The look of an open request ended (`app::open`): the project, or why not. The window that waits for it is kept
    /// under the look's number.
    Opened {
        flight: u64,
        project: Arc<villa::Result<crate::project::Project>>,
    },
    /// The recent list was written without ROOT (`project.forget-recent`): the roots it holds now (none when there is
    /// no list), or why it was not.
    Forgot {
        root: std::path::PathBuf,
        done: Arc<villa::Result<Option<Vec<std::path::PathBuf>>>>,
    },
    /// The recent list was written after an open: the roots it holds now.
    Recent(Vec<std::path::PathBuf>),
    /// A recent folder was looked at (`App::check_recent`), and whether it is gone.
    Gone(std::path::PathBuf, bool),
    /// The desktop's file chooser ended window WINDOW's request NUMBER (`app::chooser`).
    Chosen {
        window: u64,
        number: u64,
        answer: Box<skel::dialog::Answer>,
    },
    /// Whether the desktop asks for less motion (`skel::less_motion`).
    LessMotion(bool),
    /// A new file was made for window WINDOW, and opens in it.
    Created {
        window: u64,
        path: std::path::PathBuf,
    },
}

/// The hub, the pool and the way to the UI thread. Cheap to clone.
#[derive(Clone)]
pub struct Link {
    hub: Arc<Hub>,
    pool: saman::Handle,
    post: Post<Msg>,
}

impl Link {
    pub fn new(hub: Hub, pool: saman::Handle, post: Post<Msg>) -> Link {
        Link {
            hub: Arc::new(hub),
            pool,
            post,
        }
    }

    pub fn hub(&self) -> &Hub {
        &self.hub
    }

    /// The pool the link's tasks run on.
    pub fn pool(&self) -> &saman::Handle {
        &self.pool
    }

    /// The connection that answers now, by its number; none while the link is not ready.
    pub fn connection(&self) -> Option<u64> {
        let hub = self.hub();
        hub.state().is_ready().then(|| hub.connection())
    }

    /// The number of the connection that a call queued now goes on: this one when the link is ready, else the next.
    pub fn connection_of_a_call(&self) -> u64 {
        let hub = self.hub();
        hub.connection() + u64::from(!hub.state().is_ready())
    }

    /// Tells the UI thread.
    pub fn tell(&self, m: Msg) {
        self.post.send(m);
    }
}
