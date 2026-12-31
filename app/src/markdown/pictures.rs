//! The pictures of a page (docs/guide/markdown.md, "Pictures"): a file of the window's project, read when the page draws
//! it and after the hub said that it is not private. Its pixels are kept while it is in view. Nothing is asked of the web.
//!
//! A file is read only when its path, with every link followed, is a normal file in the window's project (with no project:
//! in the folder of the page's file or below), of at most [`MOST_BYTES`] bytes and [`MOST_PIXELS`] pixels. Nothing waits
//! on the UI thread: the hub is asked on the pool, and the file is read on a thread that may block.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use glitnir::images::{Unshown, picture};
use kvardi::{Lp, Scale};
use runstav::methods::files::Privacy;
use smidja::TabId;

use super::Block;
use super::links::{Goes, goes, tidy};
use crate::frame::App;
use crate::link::{Link, Msg};
use crate::models::Keep;

/// The bytes of a picture's file at most.
const MOST_BYTES: u64 = 32 << 20;

/// The pixels of a picture at most, in its file and as it is drawn.
const MOST_PIXELS: i64 = 40_000_000;

const AWAY: &str = "drgnx cannot check this picture now.";
const OUTSIDE: &str = "This picture is outside the project.";

/// What a picture's row shows: the picture, or why not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pic {
    pub shown: mynd::Shown,
    /// Why there is no picture; empty: there is one, or it is on its way.
    pub why: &'static str,
}

impl Hash for Pic {
    fn hash<H: Hasher>(&self, h: &mut H) {
        let serial = self.shown.pixels.as_ref().map(|p| p.serial);
        (self.shown.key, self.shown.natural, serial, self.why).hash(h);
    }
}

/// One picture of one page.
#[derive(Default)]
struct Held {
    pic: Pic,
    /// The width in device pixels of the read that runs.
    asked: Option<u32>,
    /// The file or the hub's link changed while that read ran: what it brings may be old, so it is read once more.
    again: bool,
    /// The colour that a clear part of the pixels was laid over.
    ground: u32,
    watches: Vec<eitri::watch::Watch>,
}

/// What a read tells the UI thread.
enum Told {
    Read {
        key: u64,
        got: Result<(mynd::Pixels, (u32, u32)), &'static str>,
        ground: u32,
        watches: Vec<eitri::watch::Watch>,
    },
    /// The file of the picture changed.
    Changed(u64),
}

/// The pictures of the pages that show.
pub(crate) struct Pictures {
    next: u64,
    /// By tab and target.
    held: BTreeMap<(u64, String), Held>,
    tx: Sender<Told>,
    rx: Receiver<Told>,
    /// A scene's made files by target, in place of the disk and the hub.
    made: Option<BTreeMap<String, Vec<u8>>>,
}

impl Default for Pictures {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Pictures {
            next: 0,
            held: BTreeMap::new(),
            tx,
            rx,
            made: None,
        }
    }
}

/// The width in device pixels that a picture of the size NATURAL takes in a box of BOXED device pixels.
fn target(boxed: u32, natural: (u32, u32), scale: &Scale) -> u32 {
    let full = Lp(natural.0 as f32).to_px(scale).0;
    boxed.min(u32::try_from(full).unwrap_or(0)).max(1)
}

/// The pixels of the file REAL as they are drawn in a box of BOXED device pixels, and the file's size.
fn read(
    b: &saman::Blocking,
    real: &Path,
    boxed: u32,
    scale: &Scale,
    ground: u32,
) -> Result<(mynd::Pixels, (u32, u32)), &'static str> {
    const UNREAD: &str = "drgnx cannot read this file.";
    let meta = eitri::fs::metadata(b, real).map_err(|_| UNREAD)?;
    if !meta.is_file() {
        return Err("This is not a file.");
    }
    if meta.len() > MOST_BYTES {
        return Err("The file is larger than 32 MB.");
    }
    let bytes = eitri::fs::read_capped(b, real, MOST_BYTES).map_err(|_| UNREAD)?;
    decoded(&bytes, boxed, scale, ground)
}

/// The pixels of the file BYTES as they are drawn in a box of BOXED device pixels, and the file's size.
fn decoded(
    bytes: &[u8],
    boxed: u32,
    scale: &Scale,
    ground: u32,
) -> Result<(mynd::Pixels, (u32, u32)), &'static str> {
    let pic = picture(bytes, MOST_PIXELS, ground).map_err(Unshown::sentence)?;
    let natural = (pic.width, pic.height);
    let wide = target(boxed, natural, scale);
    let high = u64::from(pic.height) * u64::from(wide) / u64::from(pic.width.max(1));
    if high * u64::from(wide) > MOST_PIXELS as u64 {
        return Err(Unshown::TooLarge.sentence());
    }
    let (mut width, mut height, mut argb) = (pic.width, pic.height, pic.argb);
    if wide != width {
        let full = glitnir::atlas::Mask {
            w: width,
            h: height,
            bearing_x: 0,
            bearing_y: 0,
            data: glitnir::atlas::MaskData::Bgra(argb),
        };
        let small = glitnir::atlas::scale_strike(&full, width, wide);
        (width, height) = (small.w, small.h);
        argb = match small.data {
            glitnir::atlas::MaskData::Bgra(pixels) => pixels,
            _ => return Err(Unshown::Broken.sentence()),
        };
    }
    static SERIAL: AtomicU32 = AtomicU32::new(1);
    let pixels = mynd::Pixels {
        serial: SERIAL.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        argb,
    };
    Ok((pixels, natural))
}

/// One picture to read.
struct Ask {
    key: u64,
    /// The path as the page writes it, from the page's folder.
    path: PathBuf,
    /// What it must be in.
    inside: PathBuf,
    boxed: u32,
    scale: Scale,
    ground: u32,
}

/// The read of ASK: the place, the hub's word, then the file.
async fn told(link: Link, ask: Ask, tx: Sender<Told>) -> Told {
    let key = ask.key;
    let ground = ask.ground;
    let refused = |why| Told::Read {
        key,
        got: Err(why),
        ground,
        watches: Vec::new(),
    };
    let real = eitri::fs::canonicalize_async(&ask.path).await;
    let inside = eitri::fs::canonicalize_async(&ask.inside).await;
    let (Ok(real), Ok(inside)) = (real, inside) else {
        return refused("There is no such file.");
    };
    if !real.starts_with(&inside) {
        return refused(OUTSIDE);
    }
    // the name as written and the file that it leads to: neither may be private
    let both = vec![ask.path.clone(), real.clone()];
    let said = crate::private::answered(&link, both, Vec::new()).await;
    if said.files.iter().any(|(_, word)| word.is_none()) {
        return refused(AWAY);
    }
    if said
        .files
        .iter()
        .any(|(_, word)| *word != Some(Privacy::Normal))
    {
        return refused("This file is private.");
    }
    let post = link.clone();
    let read = saman::spawn_blocking("app:picture-read", move |b| {
        // the watches are made before the read, so that no change falls between them
        let changed = move || {
            saman::delivered(tx.send(Told::Changed(key)), "a changed picture");
            post.tell(Msg::Pictures);
        };
        let watches = crate::pane::watches(b, &ask.path, &changed);
        Told::Read {
            key,
            got: read(b, &real, ask.boxed, &ask.scale, ground),
            ground,
            watches,
        }
    });
    read.await
        .unwrap_or_else(|_| refused("drgnx cannot read this file."))
}

impl App {
    /// The pictures of the pages: what a read told, which ones are drawn, what is read now and what is given back.
    /// ROWS_NEW: the rows of a page were written anew, so each picture's row gets its picture again. Whether a row changed.
    pub(super) fn sync_pictures(&mut self, rows_new: bool) -> bool {
        let mut moved = rows_new;
        while let Ok(told) = self.pictures.rx.try_recv() {
            moved |= self.picture_told(told);
        }
        let wanted: BTreeSet<(u64, String)> = self
            .readings
            .open
            .iter()
            .flat_map(|(tab, v)| {
                v.rows.iter().filter_map(|row| match &row.block {
                    Block::Picture { target, .. } => Some((*tab, target.clone())),
                    _ => None,
                })
            })
            .filter(|(_, target)| matches!(goes(target), Goes::File(..)))
            .collect();
        let gone: Vec<(u64, String)> = self
            .pictures
            .held
            .keys()
            .filter(|k| !wanted.contains(*k))
            .cloned()
            .collect();
        for k in gone {
            if let Some(held) = self.pictures.held.remove(&k) {
                self.drop_watches(held.watches);
            }
        }
        for k in wanted {
            let next = &mut self.pictures.next;
            self.pictures.held.entry(k).or_insert_with(|| {
                *next += 1;
                moved = true;
                let mut held = Held::default();
                held.pic.shown.key = *next;
                held
            });
        }
        if self.pictures.held.is_empty() {
            return false;
        }
        let windows: Vec<u64> = self.window_ids().into_iter().collect();
        let mut drawn: BTreeMap<u64, u32> = BTreeMap::new();
        for d in self.docs.documents().pictures_drawn(&windows) {
            let wide = drawn.entry(d.key).or_default();
            *wide = (*wide).max(d.width);
        }
        let ground = {
            let c = self.theme().colour(mot::Token::Editor);
            u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)
        };
        let mut reads = Vec::new();
        for ((tab, to), held) in &mut self.pictures.held {
            let Some(&boxed) = drawn.get(&held.pic.shown.key) else {
                moved |= held.pic.shown.pixels.take().is_some();
                continue;
            };
            if !held.pic.why.is_empty() || held.asked.is_some() || boxed == 0 {
                continue;
            }
            reads.push((*tab, to.clone(), held.pic.shown.key, boxed));
        }
        for (tab, to, key, boxed) in reads {
            let file = self.file_of_tab(TabId(tab));
            let Some((os, file)) = file.map(|(os, file)| (os, file.to_path_buf())) else {
                continue;
            };
            let scale = self.scale_of(os);
            let k = (tab, to);
            let fits = self.pictures.held.get(&k).is_some_and(|h| {
                let shown = &h.pic.shown;
                let wide = target(boxed, shown.natural, &scale);
                h.ground == ground && shown.pixels.as_ref().is_some_and(|p| p.width == wide)
            });
            if fits {
                continue;
            }
            if let Some(made) = &self.pictures.made {
                let got = match made.get(&k.1) {
                    Some(bytes) => decoded(bytes, boxed, &scale, ground),
                    None => Err("There is no such file."),
                };
                moved |= self.picture_told(Told::Read {
                    key,
                    got,
                    ground,
                    watches: Vec::new(),
                });
                continue;
            }
            let ask = Ask {
                key,
                path: PathBuf::new(),
                inside: PathBuf::new(),
                boxed,
                scale,
                ground,
            };
            let why = self.ask_picture(os, &file, &k.1, ask);
            if let Some(held) = self.pictures.held.get_mut(&k) {
                match why {
                    Ok(()) => held.asked = Some(boxed),
                    Err(why) => {
                        held.pic.why = why;
                        moved = true;
                    }
                }
            }
        }
        if !moved {
            return false;
        }
        self.write_pictures()
    }

    /// The read of the picture TO of the page of FILE in window OS is started; why not.
    fn ask_picture(
        &mut self,
        os: u64,
        file: &Path,
        to: &str,
        mut ask: Ask,
    ) -> Result<(), &'static str> {
        let Goes::File(path, _) = goes(to) else {
            return Err(Unshown::Format.sentence());
        };
        let kind = Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(
            kind.as_deref(),
            Some("png" | "jpg" | "jpeg" | "gif" | "webp")
        ) {
            return Err(Unshown::Format.sentence());
        }
        let folder = file.parent().ok_or(OUTSIDE)?.to_path_buf();
        let root = self.project_at(os).map(|p| p.root().to_path_buf());
        // as git hosts read it, a path from "/" is from the project's folder
        let full = match (path.strip_prefix('/'), &root) {
            (Some(rest), Some(root)) => tidy(&root.join(rest)),
            _ => tidy(&folder.join(&path)),
        };
        let inside = root.unwrap_or(folder);
        if !full.starts_with(&inside) {
            return Err(OUTSIDE);
        }
        let link = self.link.clone().filter(|l| l.connection().is_some());
        let link = link.ok_or(AWAY)?;
        (ask.path, ask.inside) = (full, inside);
        let tx = self.pictures.tx.clone();
        link.pool()
            .clone()
            .spawn("app:picture", async move {
                let told = told(link.clone(), ask, tx.clone()).await;
                saman::delivered(tx.send(told), "a read picture");
                link.tell(Msg::Pictures);
            })
            .detach("a read of a picture ends");
        Ok(())
    }

    fn picture_told(&mut self, told: Told) -> bool {
        let key = match &told {
            Told::Read { key, .. } | Told::Changed(key) => *key,
        };
        let held = self
            .pictures
            .held
            .values_mut()
            .find(|h| h.pic.shown.key == key);
        let Some(held) = held else {
            if let Told::Read { watches, .. } = told {
                self.drop_watches(watches);
            }
            return false;
        };
        match told {
            Told::Changed(_) => {
                held.again = held.asked.is_some();
                held.pic.why = "";
                held.pic.shown.pixels = None;
                true
            }
            Told::Read {
                got,
                ground,
                watches,
                ..
            } => {
                held.asked = None;
                held.ground = ground;
                match got {
                    Ok((pixels, natural)) => {
                        held.pic.shown.natural = natural;
                        held.pic.shown.pixels = Some(Arc::new(pixels));
                        held.pic.why = "";
                    }
                    Err(why) => {
                        held.pic.shown.pixels = None;
                        held.pic.why = why;
                    }
                }
                if std::mem::take(&mut held.again) {
                    (held.pic.why, held.pic.shown.pixels) = ("", None);
                }
                let old = std::mem::replace(&mut held.watches, watches);
                self.drop_watches(old);
                true
            }
        }
    }

    /// The hub's link changed: a picture that waited for it is asked for again when it is drawn. A read that runs was
    /// asked over the link as it was, and its answer may come after this word of the link, so it is read once more too.
    /// Whether a row changed: only a row that shows the picture's place again is drawn, and only a drawn one is read.
    pub(crate) fn pictures_hub(&mut self) -> bool {
        let mut waited = false;
        for held in self.pictures.held.values_mut() {
            held.again |= held.asked.is_some();
            if held.pic.why == AWAY {
                held.pic.why = "";
                waited = true;
            }
        }
        waited && self.write_pictures()
    }

    /// Each picture's row shows what is held of it; whether a row was written.
    fn write_pictures(&mut self) -> bool {
        let mut rows = Vec::new();
        for (tab, v) in &self.readings.open {
            for (i, row) in v.rows.iter().enumerate() {
                let Block::Picture { target, .. } = &row.block else {
                    continue;
                };
                let held = self.pictures.held.get(&(*tab, target.clone()));
                if let (Some(held), Some((_, o))) = (held, v.own.get(i)) {
                    rows.push((*o, held.pic.clone()));
                }
            }
        }
        if rows.is_empty() {
            return false;
        }
        self.engine.write(tafl::Origin::Model, |w| {
            for (o, pic) in rows {
                o.update(w, |m| m.pic = Keep(pic));
            }
        });
        true
    }

    /// A scene's pictures: the files FILES by target; any other target is not there.
    pub(crate) fn made_pictures(&mut self, files: BTreeMap<String, Vec<u8>>) {
        self.pictures.made = Some(files);
    }

    /// What each picture of the page of window OS shows, for a test: its target, and why not or its size.
    #[doc(hidden)]
    pub fn page_pictures(&mut self, os: u64) -> Vec<(String, String)> {
        let Some(tab) = self.current_tab(os) else {
            return Vec::new();
        };
        let mine = self.pictures.held.iter().filter(|((t, _), _)| *t == tab.0);
        mine.map(|((_, to), h)| {
            let shown = &h.pic.shown;
            let said = match &shown.pixels {
                Some(p) => format!("{}x{}", p.width, p.height),
                None => h.pic.why.to_owned(),
            };
            (to.clone(), said)
        })
        .collect()
    }
}
