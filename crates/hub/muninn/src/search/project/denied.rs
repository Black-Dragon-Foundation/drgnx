//! What the user keeps out goes out of a project's stores at its open, before anything answers from them.
//!
//! - **The deny-list**: the rows of the code index (the base's and each worktree's), the hunks of the change history, and the
//!   vectors that only they had.
//! - **The settings** (`search.rules`, `search.off`), at the first open under other ones: the rows of what they ignore, the
//!   vectors of that and of what is `no-embed` (the pass after the open brings a `no-embed` file's row back, without a
//!   vector), and everything when the search is off, the change history too. Under rules alone the history keeps the text of
//!   these files for the search by word, as it does for a commit that it reads under such a rule ([`Treat::Keyword`]).
//!
//! While a project is open, its index passes check each file against the list that is in force and the rules that it was
//! opened with; other settings open it again.

use super::*;
use crate::search::history::Treat;
use hrafn::rules::RuleSet;
use hrafn::snapshot::Change;
use hrafn::{FileRow, View};

/// Vectors of files that are out may be left in the caches: set in the transaction that takes their rows out, and cleared
/// when the vectors are gone, so an open that was cut between the two ends the work at the next one.
const META_FORGET: &str = "deny.forget-vectors";

/// The settings that the stores hold to: written when what they keep out is gone, so an open that was cut before does the
/// work again.
const META_RULES: &str = "rules.of-settings";

/// What the settings keep out, for the stores that were made under other ones.
#[derive(Clone)]
enum NewRules {
    /// The search is off: everything.
    Off,
    By(Filter),
}

impl NewRules {
    /// Whether the row of REL goes.
    fn drops(&self, b: &saman::Blocking, rel: &str) -> bool {
        match self {
            NewRules::Off => true,
            NewRules::By(rules) => !rules.keeps_row(b, rel),
        }
    }

    /// How the history keeps the hunks of REL.
    fn treat(&self, b: &saman::Blocking, rel: &str) -> Treat {
        match self {
            // the history goes whole
            NewRules::Off => Treat::Names,
            NewRules::By(rules) => rules.treat(b, rel),
        }
    }
}

/// A row of a view: its tree (0: the base), its path, and whether it is content (no: a tombstone).
type Seen = (i64, String, bool);

impl Inner {
    /// Whether LIST keeps REL under ROOT out; asks the disk only for a path that an entry of the list is near.
    /// CROSSES is [`DenyList::crosses`] of ROOT, asked once for all its paths.
    fn denied_by(
        list: &Arc<DenyList>,
        b: &saman::Blocking,
        root: &Path,
        rel: &str,
        crosses: bool,
        sieve: &Sieve,
    ) -> bool {
        let at = root.join(rel);
        !sieve.clears(b, list, &at)
            && (crosses || list.may_hold(&at) || sieve.second_name(b, list, &at))
            && sieve.check(b, list, &at) != Verdict::Allowed
    }

    /// Everything of the files that LIST denies or that the settings keep out, out of the project's stores.
    pub(super) async fn drop_kept_out(&self, list: &Arc<DenyList>) -> Result<(), ProjectError> {
        // a history that was never read has nothing to drop, and is not made here
        let path = super::super::history::history_path(&self.state_dir, &self.id);
        let has_history = eitri::fs::present_async(&path).await;
        let settings = settings_text(&self.config);
        let new_rules = if self.store.meta_get(META_RULES).await?.as_ref() == Some(&settings) {
            None
        } else {
            self.new_rules(has_history).await?
        };
        let changes = self.rows_out(list, new_rules.as_ref()).await?;
        if !changes.is_empty() {
            tracing::info!(
                "search: {}: the deny-list and the settings take {} rows out of the index",
                self.root.display(),
                changes.len()
            );
            self.mark_and(changes).await?;
        }
        let owes = self
            .store
            .meta_get(META_FORGET)
            .await?
            .is_some_and(|v| v == "1");
        let (list_now, base) = (list.clone(), self.base.clone());
        let reached = saman::blocking::FS
            .run("muninn-deny-reach", move |b| list_now.reaches(b, &base))
            .await?;
        let looks = owes || new_rules.is_some() || reached;
        let history = if looks && has_history {
            Some(self.history().await?)
        } else {
            None
        };
        if let (Some(h), Some(NewRules::Off)) = (&history, &new_rules) {
            self.mark_and(Vec::new()).await?;
            h.clear().await?;
        } else if let Some(h) = &history {
            let (list, base, kept) = (list.clone(), self.base.clone(), h.kept_paths().await?);
            let (names, words): (Vec<String>, Vec<String>) = saman::blocking::FS
                .run("muninn-deny-history", move |b| {
                    let (mut names, mut words) = (Vec::new(), Vec::new());
                    let (crosses, sieve) = (list.crosses(b, &base), Sieve::default());
                    for p in kept {
                        let treat = new_rules.as_ref().map(|r| r.treat(b, &p));
                        if treat == Some(Treat::Names)
                            || Inner::denied_by(&list, b, &base, &p, crosses, &sieve)
                        {
                            names.push(p);
                        } else if treat == Some(Treat::Keyword) {
                            words.push(p);
                        }
                    }
                    (names, words)
                })
                .await?;
            if !names.is_empty() || !words.is_empty() {
                self.mark_and(Vec::new()).await?;
                h.names_only(names).await?;
                h.words_only(words).await?;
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
                "search: {}: {n} vectors of files that are kept out are gone",
                self.root.display()
            );
            self.store.meta_set(META_FORGET, "0").await?;
        }
        if self.store.meta_get(META_RULES).await?.as_ref() != Some(&settings) {
            self.store.meta_set(META_RULES, &settings).await?;
        }
        Ok(())
    }

    /// The rules of the settings now, for stores that were made under other ones; none when the stores are empty.
    async fn new_rules(&self, has_history: bool) -> Result<Option<NewRules>, ProjectError> {
        let has_rows: bool = self
            .store
            .handle()
            .read(|c| {
                let any = c.query_row("select exists(select 1 from file)", [], |r| r.get(0))?;
                Ok(any)
            })
            .await
            .map_err(StoreError::from)?;
        if !has_rows && !has_history {
            return Ok(None);
        }
        if self.config.off {
            return Ok(Some(NewRules::Off));
        }
        let (base, user) = (self.base.clone(), self.config.user.clone());
        // the list has its own say on each row
        let any: Arc<hrafn::rules::Allow<'static>> = Arc::new(|_: &saman::Blocking, _: &str| true);
        let rules = clock::blocking(move |b| Filter::read(b, &base, &user, any))
            .await
            .map_err(io::Error::other)??;
        Ok(Some(NewRules::By(rules)))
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

    /// What takes the files that LIST denies, and those that RULES drop, out of every view. The base's rows go first: that
    /// gives each worktree a row of its own for a file that it showed through the base, and the worktree's part then takes
    /// out the ones that are denied there (a worktree is another folder, so the list may deny a file in one and not in the
    /// other).
    async fn rows_out(
        &self,
        list: &Arc<DenyList>,
        rules: Option<&NewRules>,
    ) -> Result<Vec<Change>, ProjectError> {
        let trees: Vec<(hrafn::TreeId, PathBuf)> = self
            .store
            .trees()
            .await?
            .into_iter()
            .map(|t| (t.id, PathBuf::from(t.root)))
            .collect();
        let roots: Vec<PathBuf> = std::iter::once(self.base.clone())
            .chain(trees.iter().map(|(_, r)| r.clone()))
            .collect();
        let list_now = list.clone();
        let reaches = saman::blocking::FS
            .run("muninn-deny-reach", move |b| {
                roots.iter().any(|r| list_now.reaches(b, r))
            })
            .await?;
        if rules.is_none() && !reaches {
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
        let (list, base, rules) = (list.clone(), self.base.clone(), rules.cloned());
        Ok(saman::blocking::FS
            .run("muninn-deny-rows", move |b| {
                let linked: HashMap<&Path, bool> = std::iter::once(base.as_path())
                    .chain(trees.iter().map(|(_, root)| root.as_path()))
                    .map(|root| (root, list.crosses(b, root)))
                    .collect();
                let sieve = Sieve::default();
                changes_of(&rows, &base, &trees, |root, rel| {
                    let crosses = linked.get(root).copied().unwrap_or(true);
                    rules.as_ref().is_some_and(|r| r.drops(b, rel))
                        || Inner::denied_by(&list, b, root, rel, crosses, &sieve)
                })
            })
            .await?)
    }
}

/// CONFIG as the text that [`META_RULES`] keeps.
fn settings_text(config: &Config) -> String {
    let RuleSet {
        include,
        ignore,
        no_embed,
    } = &config.user;
    serde_json::json!({
        "off": config.off,
        "include": include,
        "ignore": ignore,
        "no-embed": no_embed,
    })
    .to_string()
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
