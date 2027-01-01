//! The card that the user reads before a yes, and what needs one: an address that the user gives, an update that
//! reaches more, going back a version (docs/develop/packs.md, "What the card says"). The hub compares and refuses
//! here; a view is never the guard.

use super::*;
use runstav::methods::shelf::{
    Card, Part, Reach, ShelfAdd, ShelfInspect, ShelfPage, ShelfUpdate, ShelfVersion,
};
use skald::card;
use skald::check::{Claims, Source as From};
use skald::fetch::HEAD;
use skald::manifest::Manifest;
use skald::store::Entry;

/// The most bytes of the files of an extension: they are texts.
const MAX_TREE: u64 = 16 << 20;

/// What was read of an extension at its source.
struct Read {
    manifest: Manifest,
    hash: String,
    commit: String,
    size: u64,
    /// Why the files of a stranger are refused.
    problem: Option<String>,
}

/// The bytes of the files under DIR, links not followed; it stops past CAP.
pub(super) fn bytes_under(b: &saman::Blocking, dir: &Path, cap: u64) -> u64 {
    let mut total = 0;
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = eitri::fs::read_dir(b, &dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = eitri::fs::symlink_metadata(b, entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                dirs.push(entry.path());
            } else {
                total += meta.len();
            }
            if total > cap {
                return total;
            }
        }
    }
    total
}

fn lines(lines: Vec<card::Reach>) -> Vec<Reach> {
    lines
        .into_iter()
        .map(|l| Reach {
            kind: l.kind.to_owned(),
            name: l.name,
            value: l.value,
        })
        .collect()
}

/// An address that the user gave, in the one form that is fetched and shown.
fn checked_address(address: &str) -> Result<(), Error> {
    skald::others::address(address).map_err(|e| invalid(e.message()))
}

fn checked_commit(commit: &str) -> Result<(), Error> {
    let hex = commit.len() == 40 || commit.len() == 64;
    if commit == HEAD || (hex && commit.bytes().all(|c| c.is_ascii_hexdigit())) {
        return Ok(());
    }
    Err(invalid("a commit is its full hash"))
}

fn named_row(address: String, commit: String) -> Row {
    Row {
        id: String::new(),
        name: String::new(),
        version: String::new(),
        address,
        commit,
        folder: None,
        hash: String::new(),
        size: 0,
        endings: Vec::new(),
        names: Vec::new(),
        kinds: Vec::new(),
        needs: None,
        ready: BTreeMap::new(),
        uses: Vec::new(),
        withdrawn: None,
        leaves: Vec::new(),
    }
}

impl Shelf {
    /// The extension of ROW as it is at its source; the files that were fetched are removed again.
    fn read_source(
        &self,
        b: &saman::Blocking,
        row: &Row,
        folder: Option<&Path>,
        ours: bool,
    ) -> Result<Read, Error> {
        let dirs = self.dirs()?;
        let staging = dirs.staging(self.ops.fetch_add(1, Ordering::Relaxed));
        skald::operate::discard(b, &staging);
        let options = kvedja::packs_cli::job_options(b, &dirs.env, &staging.join("job"));
        let (from_folder, from_git);
        let source: &dyn Source = match folder {
            Some(folder) => {
                from_folder = Folder(folder.to_path_buf());
                &from_folder
            }
            None => {
                from_git = Git(&options);
                &from_git
            }
        };
        let read = store::look(b, row, source, &staging)
            .map_err(|e| invalid(e.message()))
            .and_then(|looked| {
                let size = bytes_under(b, &looked.tree, MAX_TREE);
                if size > MAX_TREE {
                    return Err(invalid("the files of the extension are larger than 16 MiB"));
                }
                let problem = (!ours)
                    .then(|| {
                        let report = skald::dir::check_dir(
                            b,
                            &looked.tree,
                            From::Fetched,
                            &Claims::default(),
                        );
                        let first = report.problems.first();
                        first.map(|p| format!("{}: {}", p.path, p.message))
                    })
                    .flatten();
                Ok(Read {
                    manifest: looked.manifest,
                    hash: looked.hash,
                    commit: looked.commit,
                    size,
                    problem,
                })
            });
        skald::operate::discard(b, &staging);
        read
    }

    /// The manifest of the installed extension ENTRY.
    pub(super) fn manifest_of(
        &self,
        b: &saman::Blocking,
        entry: &Entry,
    ) -> Result<Manifest, Error> {
        let at = store::folder(&self.dirs()?.data, &entry.id, &entry.hash);
        skald::dir::manifest_of(b, &at).map_err(|e| internal(e.message))
    }

    /// The card of what was READ from ADDRESS.
    fn card_of(
        &self,
        b: &saman::Blocking,
        record: &Store,
        list: Option<&List>,
        read: &Read,
        address: &str,
    ) -> Result<Card, Error> {
        let m = &read.manifest;
        let rows: &[Row] = list.map_or(&[], |l| &l.rows);
        let listed = rows.iter().find(|r| r.id == m.pack);
        let ours = listed.is_some_and(|r| r.address == address);
        let installed = record.get(&m.pack);
        let mut refused = None;
        if !ours {
            if listed.is_some() {
                refused = Some(format!(
                    "{:?} is the id of an extension of drgnx: it comes from our list only",
                    m.pack
                ));
            } else if installed.is_some_and(|e| e.address != address) {
                refused = Some(format!(
                    "another extension named {:?} is installed: remove it first",
                    m.pack
                ));
            }
            refused = refused
                .or_else(|| card::shown(m).err().map(|e| e.message().to_owned()))
                .or_else(|| read.problem.clone());
        }
        // a text that cannot be shown is not sent at all
        let shown = ours || card::shown(m).is_ok();
        let old = match installed {
            Some(entry) => Some(self.manifest_of(b, entry)?),
            None => None,
        };
        let taken = m
            .files
            .extensions
            .iter()
            .filter(|end| {
                !ours
                    && rows
                        .iter()
                        .any(|r| r.id != m.pack && r.endings.contains(end))
            })
            .cloned()
            .collect();
        // with its only part refused there is nothing to say yes to
        let refused = refused.or_else(|| {
            let why = m.agent_refused.as_ref()?;
            card::parts(m)
                .is_empty()
                .then(|| format!("This extension cannot be added: {why}"))
        });
        let mut card = Card {
            id: if skald::list::plain_id(&m.pack) {
                m.pack.clone()
            } else {
                String::new()
            },
            name: m.name.clone(),
            summary: m.summary.clone(),
            version: m.version.clone(),
            license: m.license.clone(),
            address: address.to_owned(),
            commit: read.commit.clone(),
            hash: read.hash.clone(),
            size: read.size,
            ours,
            installed: installed.map(|e| e.version.clone()),
            parts: card::parts(m)
                .into_iter()
                .map(|p| Part {
                    kind: p.kind.to_owned(),
                    name: p.name,
                })
                .collect(),
            reach: lines(card::reach(m)),
            added: lines(old.map_or_else(Vec::new, |old| card::added(&old, m))),
            endings: m.files.extensions.clone(),
            names: m.files.names.clone(),
            taken,
            refused,
        };
        if !shown {
            card.name = card.id.clone();
            for text in [&mut card.summary, &mut card.version, &mut card.license] {
                text.clear();
            }
            card.parts.clear();
            card.reach.clear();
            card.added.clear();
            card.endings.clear();
            card.names.clear();
            card.taken.clear();
        }
        Ok(card)
    }

    /// `extensions/inspect`.
    pub fn inspect(&self, b: &saman::Blocking, p: ShelfInspect) -> Result<Card, Error> {
        let folder = p.folder.map(|f| PathBuf::from(f.as_str()));
        if let Some(folder) = &folder {
            // a copy with no list holds repositories alone: an address needs none
            let list = Folder::list(b, folder);
            if eitri::fs::is_file(b, list.join(store::LIST)) {
                self.take(b, &list)?;
            }
        }
        let record = self.record(b)?;
        let list = self.current(b, &record).map(|(list, _)| list);
        let listed = |id: &str| list.as_ref()?.rows.iter().find(|r| r.id == id).cloned();
        let commit = p.commit.unwrap_or_else(|| HEAD.to_owned());
        let (row, ours) = match (p.id, p.address) {
            (Some(id), None) => match (listed(&id), record.get(&id)) {
                (Some(row), _) => (row, true),
                (None, Some(entry)) => {
                    checked_commit(&commit)?;
                    let mut row = named_row(entry.address.clone(), commit);
                    row.id = id;
                    (row, false)
                }
                (None, None) => return Err(invalid(format!("{id} is not in the list"))),
            },
            (None, Some(address)) => {
                checked_address(&address)?;
                checked_commit(&commit)?;
                (named_row(address, commit), false)
            }
            _ => return Err(invalid("name an extension by its id or by its address")),
        };
        // the files of our list are bound by its hash; a stranger's are read as they are
        let mut wanted = row.clone();
        if !ours {
            wanted.hash = String::new();
        }
        let read = self.read_source(b, &wanted, folder.as_deref(), ours)?;
        let card = self.card_of(b, &record, list.as_ref(), &read, &row.address)?;
        if ours && card.installed.is_some() {
            saman::lock(&self.held)
                .asks
                .insert(card.id.clone(), (card.hash.clone(), !card.added.is_empty()));
            (self.told)(BTreeSet::from([card.id.clone()]));
        }
        Ok(card)
    }

    /// Puts the files of CARD in place, which are not of our list, with the ENDINGS that the user gave it.
    fn put_unlisted(
        &self,
        b: &saman::Blocking,
        card: &Card,
        endings: Vec<String>,
        folder: Option<&Path>,
    ) -> Result<(), Error> {
        let dirs = self.dirs()?;
        let staging = dirs.staging(self.ops.fetch_add(1, Ordering::Relaxed));
        let options = kvedja::packs_cli::job_options(b, &dirs.env, &staging.join("job"));
        let mut row = named_row(card.address.clone(), card.commit.clone());
        row.id = card.id.clone();
        row.version = card.version.clone();
        row.hash = card.hash.clone();
        let (from_folder, from_git);
        let source: &dyn Source = match folder {
            Some(folder) => {
                from_folder = Folder(folder.to_path_buf());
                &from_folder
            }
            None => {
                from_git = Git(&options);
                &from_git
            }
        };
        // a stranger's parser never runs in the editor: the grammars with no ready library stay so
        let mut placed = store::place(b, &dirs.data, &row, source, &staging).map_err(|e| {
            // no list names these files: the user's yes does
            invalid(match e.message() {
                store::NOT_THE_LIST => {
                    "The downloaded files are not the ones that were shown to you."
                }
                other => other,
            })
        })?;
        placed.entry.endings = endings;
        // its own parsers are built after the files are in place, into its own folder
        let builds = self
            .manifest_of(b, &placed.entry)
            .is_ok_and(|m| !skald::foreign::units(&m, &placed.entry).is_empty());
        {
            let _turn = self.record.enter(b);
            let mut record = self.record(b)?;
            // over a version whose parser never came, the version before stays: it has the parser that serves
            let before = record
                .get(&card.id)
                .filter(|old| old.hash != placed.entry.hash)
                .filter(|old| self.foreign_of(b, old, &[]).is_some_and(|f| !f.built()))
                .and_then(|old| old.previous.clone());
            record.replace(placed.entry);
            if let (Some(before), Some(mut entry)) = (before, record.get(&card.id).cloned()) {
                entry.previous = Some(before);
                record.put(entry);
            }
            record.removed.retain(|id| *id != card.id);
            store::write(b, &dirs.config, &record).map_err(internal)?;
            store::clear(b, &dirs.data, &record);
        }
        if builds {
            self.start_foreign(&card.id);
        }
        (self.told)(BTreeSet::from([card.id.clone()]));
        Ok(())
    }

    /// `extensions/add`: the user's yes for the card of an address.
    pub fn add(&self, b: &saman::Blocking, p: ShelfAdd) -> Result<Rows, Error> {
        if p.commit == HEAD {
            return Err(invalid("the yes is for one commit: the one of the card"));
        }
        let folder = p.folder.as_ref().map(|f| PathBuf::from(f.as_str()));
        let card = self.inspect(
            b,
            ShelfInspect {
                id: None,
                address: Some(p.address),
                commit: Some(p.commit),
                folder: p.folder,
            },
        )?;
        if let Some(why) = &card.refused {
            return Err(invalid(why));
        }
        if card.hash != p.hash {
            return Err(invalid(
                "the files are not those of the card: read it again",
            ));
        }
        if card.ours {
            return Err(invalid(
                "this is an extension of our list: install it by its id",
            ));
        }
        if let Some(end) = p.endings.iter().find(|e| !card.taken.contains(e)) {
            return Err(invalid(format!(
                ".{end} is not an ending that the card offers"
            )));
        }
        self.put_unlisted(b, &card, p.endings, folder.as_deref())?;
        self.shelf(b)
    }

    /// Whether the update of P may go on, and for our list the rows that the install then takes.
    pub(super) fn may_update(
        &self,
        b: &saman::Blocking,
        p: &ShelfUpdate,
    ) -> Result<Vec<(Row, u64)>, Error> {
        let record = self.record(b)?;
        let entry = record
            .get(&p.id)
            .ok_or_else(|| invalid(format!("{} is not installed", p.id)))?
            .clone();
        let folder = p.folder.as_ref().map(|f| PathBuf::from(f.as_str()));
        let card = self.inspect(
            b,
            ShelfInspect {
                id: Some(p.id.clone()),
                address: None,
                commit: None,
                folder: p.folder.clone(),
            },
        )?;
        if card.hash == entry.hash {
            return Ok(Vec::new());
        }
        if let Some(why) = &card.refused {
            return Err(invalid(why));
        }
        if p.hash.as_ref().is_some_and(|h| *h != card.hash) {
            return Err(invalid(
                "the files are not those of the card: read it again",
            ));
        }
        // a stranger's new files are always a new yes; ours when they reach more
        if p.hash.is_none() && (!card.ours || !card.added.is_empty()) {
            return Err(invalid(format!(
                "{} {} asks for more than the installed version: say yes to its card",
                p.id, card.version
            )));
        }
        if card.ours {
            return self.start(b, std::slice::from_ref(&p.id), folder.as_deref());
        }
        self.put_unlisted(b, &card, entry.endings, folder.as_deref())?;
        Ok(Vec::new())
    }

    /// `extensions/page`: from the disk.
    pub fn page(&self, b: &saman::Blocking, id: &str) -> Result<ShelfPage, Error> {
        let row = self.shelf(b)?.rows.into_iter().find(|r| r.id == id);
        let row = row.ok_or_else(|| invalid(format!("there is no extension {id}")))?;
        let record = self.record(b)?;
        let list = self.current(b, &record).map(|(list, _)| list);
        let listed = list
            .as_ref()
            .and_then(|l| l.rows.iter().find(|r| r.id == id));
        let mut versions = Vec::new();
        let mut shown = None;
        if let Some(entry) = record.get(id) {
            let at = store::folder(&self.dirs()?.data, id, &entry.hash);
            let read = Read {
                manifest: self.manifest_of(b, entry)?,
                hash: entry.hash.clone(),
                commit: entry.commit.clone(),
                size: bytes_under(b, &at, MAX_TREE),
                problem: None,
            };
            // the address of an install from the release's texts is empty: it is ours when the list has it
            let address = match (entry.address.is_empty(), listed) {
                (true, Some(row)) => row.address.clone(),
                _ => entry.address.clone(),
            };
            let mut card = self.card_of(b, &record, list.as_ref(), &read, &address)?;
            card.refused = None;
            card.added.clear();
            shown = Some(card);
            let version = |e: &Entry, in_use| ShelfVersion {
                version: e.version.clone(),
                commit: e.commit.clone(),
                in_use,
                kept: true,
            };
            versions.push(version(entry, true));
            versions.extend(entry.previous.iter().map(|e| version(e, false)));
        }
        if let Some(r) = listed
            && !versions.iter().any(|v| v.version == r.version)
        {
            versions.push(ShelfVersion {
                version: r.version.clone(),
                commit: r.commit.clone(),
                in_use: false,
                kept: false,
            });
        }
        Ok(ShelfPage {
            keeps: crate::extension_agents::home_holds(b, &self.dirs()?.data, id),
            row,
            card: shown,
            versions,
        })
    }

    /// `extensions/back`: to the version before, unless a list withdrew it.
    pub fn back(&self, b: &saman::Blocking, id: &str) -> Result<Rows, Error> {
        let dirs = self.dirs()?;
        {
            let _turn = self.record.enter(b);
            let mut record = self.record(b)?;
            let now = record
                .get(id)
                .ok_or_else(|| invalid(format!("{id} is not installed")))?
                .clone();
            let mut before = now
                .previous
                .clone()
                .ok_or_else(|| invalid(format!("there is no version of {id} before this one")))?;
            let list = self.current(b, &record);
            let row = list
                .as_ref()
                .and_then(|(l, _)| l.rows.iter().find(|r| r.id == id));
            let said = record.withdrawn.iter().find_map(|w| {
                let rest = w.strip_prefix(id)?.strip_prefix(' ')?;
                let (version, why) = rest.split_once(' ')?;
                (version == before.version).then(|| why.to_owned())
            });
            let why = row
                .filter(|r| r.version == before.version)
                .and_then(|r| r.withdrawn.clone())
                .or(said);
            if let Some(why) = why {
                return Err(invalid(format!(
                    "{id} {} is withdrawn: {why}",
                    before.version
                )));
            }
            let mut after = now;
            after.previous = None;
            before.previous = Some(Box::new(after));
            record.put(*before);
            store::write(b, &dirs.config, &record).map_err(internal)?;
        }
        (self.told)(BTreeSet::from([id.to_owned()]));
        self.shelf(b)
    }
}
