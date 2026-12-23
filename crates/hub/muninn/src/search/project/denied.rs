//! What the deny-list names goes out of a project's stores at its open, before anything answers from them: the rows of the
//! code index (the base's and each worktree's), the hunks of the change history, and the vectors that only they had.
//! While a project is open, its index passes check each file against the list that is in force.

use super::*;
use hrafn::snapshot::Change;
use hrafn::{FileRow, View};

/// Vectors of denied files may be left in the caches: set in the transaction that takes their rows out, and cleared when
/// the vectors are gone, so an open that was cut between the two ends the work at the next one.
const META_FORGET: &str = "deny.forget-vectors";

/// A row of a view: its tree (0: the base), its path, and whether it is content (no: a tombstone).
type Seen = (i64, String, bool);

impl Inner {
    /// Whether LIST keeps REL under ROOT out; asks the disk only for a path that an entry of the list is near.
    fn denied_by(list: &DenyList, b: &saman::Blocking, root: &Path, rel: &str) -> bool {
        let at = root.join(rel);
        list.reaches(&at) && list.check(b, &at) != Verdict::Allowed
    }

    /// Everything of the files that LIST denies, out of the project's stores.
    pub(super) async fn drop_denied(&self, list: &Arc<DenyList>) -> Result<(), ProjectError> {
        let changes = self.denied_rows(list).await?;
        if !changes.is_empty() {
            tracing::info!(
                "search: {}: the deny-list takes {} rows out of the index",
                self.root.display(),
                changes.len()
            );
            self.mark_and(changes).await?;
        }
        // a history that was never read has nothing to drop, and is not made here
        let path = super::super::history::history_path(&self.state_dir, &self.id);
        let owes = self
            .store
            .meta_get(META_FORGET)
            .await?
            .is_some_and(|v| v == "1");
        let history = if (owes || list.reaches(&self.base)) && eitri::fs::present_async(&path).await
        {
            Some(self.history().await?)
        } else {
            None
        };
        if let Some(h) = &history {
            let (list, base, kept) = (list.clone(), self.base.clone(), h.kept_paths().await?);
            let denied: Vec<String> = saman::blocking::FS
                .run("muninn-deny-history", move |b| {
                    kept.into_iter()
                        .filter(|p| Inner::denied_by(&list, b, &base, p))
                        .collect()
                })
                .await?;
            if !denied.is_empty() {
                self.mark_and(Vec::new()).await?;
                h.names_only(denied).await?;
            }
        }
        if self
            .store
            .meta_get(META_FORGET)
            .await?
            .is_some_and(|v| v == "1")
        {
            let mut n = 0;
            for ident in self.caches.stored_async().await? {
                let cache = self.caches.get(&ident).await?;
                if let Some(h) = &history {
                    n += h.forget(&cache).await?;
                }
                n += hrafn::forget(&self.store, &cache).await?;
            }
            tracing::info!(
                "search: {}: {n} vectors of denied files are gone",
                self.root.display()
            );
            self.store.meta_set(META_FORGET, "0").await?;
        }
        Ok(())
    }

    /// CHANGES and the mark that vectors are owed a removal, in one transaction.
    async fn mark_and(&self, mut changes: Vec<Change>) -> Result<(), ProjectError> {
        changes.push(Change::Meta {
            key: META_FORGET.to_string(),
            value: "1".to_string(),
        });
        self.store.apply(changes).await?.outcomes()?;
        Ok(())
    }

    /// What takes the files that LIST denies out of every view. The base's rows go first: that gives each worktree a row
    /// of its own for a file that it showed through the base, and the worktree's part then takes out the ones that are
    /// denied there (a worktree is another folder, so the list may deny a file in one and not in the other).
    async fn denied_rows(&self, list: &Arc<DenyList>) -> Result<Vec<Change>, ProjectError> {
        let trees: Vec<(hrafn::TreeId, PathBuf)> = self
            .store
            .trees()
            .await?
            .into_iter()
            .map(|t| (t.id, PathBuf::from(t.root)))
            .collect();
        if !list.reaches(&self.base) && !trees.iter().any(|(_, r)| list.reaches(r)) {
            return Ok(Vec::new());
        }
        let rows: Vec<Seen> = self
            .store
            .handle()
            .read(|c| {
                let mut st = c.prepare("select tree, path, blob is not null from file")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(StoreError::from)?;
        let (list, base) = (list.clone(), self.base.clone());
        Ok(saman::blocking::FS
            .run("muninn-deny-rows", move |b| {
                changes_of(&rows, &base, &trees, |root, rel| {
                    Inner::denied_by(&list, b, root, rel)
                })
            })
            .await?)
    }
}

/// The changes that take each file of ROWS that DENIED names out of its view: the base at BASE, and TREES.
fn changes_of(
    rows: &[Seen],
    base: &Path,
    trees: &[(hrafn::TreeId, PathBuf)],
    denied: impl Fn(&Path, &str) -> bool,
) -> Vec<Change> {
    let (in_base, gone): (Vec<&str>, Vec<&str>) = rows
        .iter()
        .filter(|(tree, _, _)| *tree == 0)
        .map(|(_, path, _)| path.as_str())
        .partition(|path| !denied(base, path));
    let mut out: Vec<Change> = gone
        .iter()
        .map(|path| Change::Remove {
            view: View::Base,
            path: (*path).to_string(),
        })
        .collect();
    if !gone.is_empty() {
        out.push(Change::PathKeys(Some(
            gone.iter().map(|p| (*p).to_string()).collect(),
        )));
    }
    let in_base: HashSet<&str> = in_base.into_iter().collect();
    for (id, root) in trees {
        let own: HashMap<&str, bool> = rows
            .iter()
            .filter(|(tree, _, _)| *tree == id.0)
            .map(|(_, path, content)| (path.as_str(), *content))
            .collect();
        // what the tree shows: its own content, and the base's files that it has no row of
        let shown: BTreeSet<&str> = own
            .iter()
            .filter(|(_, content)| **content)
            .map(|(path, _)| *path)
            .chain(
                in_base
                    .iter()
                    .chain(&gone)
                    .copied()
                    .filter(|path| !own.contains_key(path)),
            )
            .collect();
        for path in shown.into_iter().filter(|path| denied(root, path)) {
            let view = View::Tree(*id);
            out.push(if in_base.contains(path) {
                // the base keeps the file, so the tree says that it has none
                Change::Put {
                    view,
                    row: FileRow::tombstone(path),
                    content: None,
                    force: false,
                    edit_at: None,
                }
            } else {
                Change::Remove {
                    view,
                    path: path.to_string(),
                }
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The base loses what is denied in it, a worktree what is denied under its own root: by a tombstone where the base
    /// still has the file, else by its row, which the base's removal gave it.
    #[test]
    fn each_view_loses_the_files_that_are_denied_under_its_own_root() {
        let row = |tree: i64, path: &str, content: bool| (tree, path.to_string(), content);
        let rows = [
            row(0, "a", true),
            row(0, "b", true),
            row(0, "c", true),
            row(7, "a", false),
            row(7, "own", true),
        ];
        let trees = [(hrafn::TreeId(7), PathBuf::from("/wt"))];
        let text = |denied: &[&str]| -> Vec<String> {
            changes_of(&rows, Path::new("/main"), &trees, |root, rel| {
                denied.contains(&root.join(rel).to_str().unwrap())
            })
            .into_iter()
            .map(|c| match c {
                Change::Remove { view, path } => format!("{view:?} loses {path}"),
                Change::Put { view, row, .. } => {
                    assert!(row.blob.is_none());
                    format!("{view:?} hides {}", row.path)
                }
                Change::PathKeys(Some(p)) => format!("keys of {}", p.join(" ")),
                other => panic!("{other:?}"),
            })
            .collect()
        };
        let base = format!("{:?}", View::Base);
        let tree = format!("{:?}", View::Tree(hrafn::TreeId(7)));
        assert_eq!(text(&[]), Vec::<String>::new());
        assert_eq!(
            text(&["/main/b"]),
            [format!("{base} loses b"), "keys of b".to_string()]
        );
        assert_eq!(
            text(&["/wt/a", "/wt/b", "/wt/own"]),
            [format!("{tree} hides b"), format!("{tree} loses own")]
        );
        assert_eq!(
            text(&["/main/c", "/wt/c"]),
            [
                format!("{base} loses c"),
                "keys of c".to_string(),
                format!("{tree} loses c")
            ]
        );
    }
}
