//! The `streams/*` methods: the service's answers in the wire's shapes (`runstav::methods::streams`), and the front's
//! handlers that check the caller and the task and write the stream's entity.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use runstav::methods::streams::{
    CoarseRow, ConflictRow, EditParams, Edited, Events, EventsParams, ForkParams, Journal,
    JournalParams, ListParams, Listed, MergeParams, Merged, OpenParams, Opened, ResolveParams,
    Resolved, SettingSet, SettingSetParams, Settings, Status, StreamRef, StreamView, TextParams,
    UndoParams, Undone,
};
use runstav::wire::{Error, ErrorCode};

use super::Service;
use crate::dispatch::Caller;
use crate::front::Front;

/// The front's part of the streams: the service, once the hub has started it.
#[derive(Default)]
pub struct Hub {
    service: OnceLock<Arc<Service>>,
}

impl Hub {
    /// The service over the store in `dir`; starts it once.
    pub fn start(&self, dir: &Path, bus: straumr::Bus) -> villa::Result<Arc<Service>> {
        if let Some(s) = self.service.get() {
            return Ok(s.clone());
        }
        let s = Arc::new(Service::open(dir, bus)?);
        Ok(self.service.get_or_init(|| s).clone())
    }

    pub fn get(&self) -> Option<&Arc<Service>> {
        self.service.get()
    }
}

impl Service {
    /// A fork of stream `parent` for `task`; a repeat of `(actor, req)` gives the first fork.
    pub async fn fork(&self, _actor: &str, _p: ForkParams) -> villa::Result<StreamView> {
        Ok(empty_view())
    }

    pub async fn merge(&self, _actor: &str, _p: MergeParams) -> villa::Result<Merged> {
        Ok(Merged {
            into: empty_view(),
            conflicts: Vec::new(),
        })
    }

    pub async fn list(&self, _p: ListParams) -> villa::Result<Listed> {
        Ok(Listed {
            streams: vec![empty_view()],
        })
    }

    pub async fn status(&self, _p: StreamRef) -> villa::Result<Status> {
        Ok(Status {
            stream: empty_view(),
            version: 0,
            writers: Vec::<String>::new(),
            conflicts: Vec::<ConflictRow>::new(),
            coarse: Vec::<CoarseRow>::new(),
        })
    }

    pub async fn events(&self, _p: EventsParams) -> villa::Result<Events> {
        Ok(Events {
            events: Vec::new(),
            version: Vec::new(),
        })
    }

    pub async fn text(&self, _p: TextParams) -> villa::Result<runstav::methods::streams::Text> {
        Ok(runstav::methods::streams::Text {
            text: None,
            version: Vec::new(),
        })
    }

    pub async fn undo(&self, _actor: &str, _p: UndoParams) -> villa::Result<Undone> {
        Ok(Undone { events: 0 })
    }

    pub async fn resolve(&self, _actor: &str, _p: ResolveParams) -> villa::Result<Resolved> {
        Ok(Resolved {
            event: String::new(),
        })
    }

    pub async fn journal(&self, _p: JournalParams) -> villa::Result<Journal> {
        Ok(Journal {
            folder: String::new(),
            taken: Vec::new(),
        })
    }

    pub async fn setting_set(
        &self,
        _actor: &str,
        _p: SettingSetParams,
    ) -> villa::Result<SettingSet> {
        Ok(SettingSet { version: 0 })
    }

    pub async fn settings(&self, _p: StreamRef) -> villa::Result<Settings> {
        Ok(Settings {
            version: 0,
            values: Vec::new(),
        })
    }
}

fn empty_view() -> StreamView {
    StreamView {
        id: 0,
        state: String::new(),
        into: None,
        why: None,
        task: None,
        parent: None,
        branch: None,
    }
}

fn unavailable() -> Error {
    Error {
        code: ErrorCode::Internal,
        message: "the streams are not served yet".into(),
        path: None,
    }
}

pub async fn open(_f: &Front, _c: &Caller, _p: OpenParams) -> Result<Opened, Error> {
    Err(unavailable())
}

pub async fn fork(_f: &Front, _c: &Caller, _p: ForkParams) -> Result<StreamView, Error> {
    Err(unavailable())
}

pub async fn merge(_f: &Front, _c: &Caller, _p: MergeParams) -> Result<Merged, Error> {
    Err(unavailable())
}

pub async fn list(_f: &Front, _c: &Caller, _p: ListParams) -> Result<Listed, Error> {
    Err(unavailable())
}

pub async fn status(_f: &Front, _c: &Caller, _p: StreamRef) -> Result<Status, Error> {
    Err(unavailable())
}

pub async fn events(_f: &Front, _c: &Caller, _p: EventsParams) -> Result<Events, Error> {
    Err(unavailable())
}

pub async fn text(
    _f: &Front,
    _c: &Caller,
    _p: TextParams,
) -> Result<runstav::methods::streams::Text, Error> {
    Err(unavailable())
}

pub async fn undo(_f: &Front, _c: &Caller, _p: UndoParams) -> Result<Undone, Error> {
    Err(unavailable())
}

pub async fn resolve(_f: &Front, _c: &Caller, _p: ResolveParams) -> Result<Resolved, Error> {
    Err(unavailable())
}

pub async fn journal(_f: &Front, _c: &Caller, _p: JournalParams) -> Result<Journal, Error> {
    Err(unavailable())
}

pub async fn setting_set(
    _f: &Front,
    _c: &Caller,
    _p: SettingSetParams,
) -> Result<SettingSet, Error> {
    Err(unavailable())
}

pub async fn settings(_f: &Front, _c: &Caller, _p: StreamRef) -> Result<Settings, Error> {
    Err(unavailable())
}

pub async fn edit(_f: &Front, _c: &Caller, _p: EditParams) -> Result<Edited, Error> {
    Err(unavailable())
}
