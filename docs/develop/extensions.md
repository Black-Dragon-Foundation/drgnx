# Extensions

What the hub reads for the Extensions list. The hub's side (`extensions/*`) is in [the hub](hub.md#extensions).

The hub reads only `catalog.json` and the language packs of the lock (`drgnx.lock.toml`, its `[[packs]]`). The Emacs
package files (`packages.eld`, `packages-wanted.eld` and the lock's Emacs package rows) are gone, and no package is
installed through the lock. The refresh job below is the Emacs-era writer of `catalog.json`.

## The catalog file

`safn` reads `<cache>/extensions/catalog.json`. Nothing in the tree writes it now: the refresh job was a batch
command of the Emacs client and is gone, and a native refresh is not built yet. The reader's format:

### Format (`version` 1)

```json
{"version": 1, "written": 1730851200.0, "emacs": "31.1",
 "archives": [{"name": "gnu", "url": "https://elpa.gnu.org/packages/", "signed": true}],
 "packages": [{"name": "magit", "summary": "…", "keywords": ["git"], "maintainer": "…", "url": "…",
               "commit": "9be04d7…", "revdesc": "…", "kind": "tar",
               "versions": [{"archive": "melpa", "version": "20261104.815", "reqs": [["dash", "2.19"]]}],
               "candidate": {"archive": "melpa", "version": "20261104.815"},
               "update": {"from": "4.1", "to": "4.2", "from_commit": "…", "to_commit": "…"},
               "held": false, "incompat": false, "downloads": 4212345}],
 "builtins": [{"name": "eglot", "version": "1.17", "summary": "…"}],
 "skipped": [{"archive": "melpa", "name": "odd", "why": "its summary is not text"}]}
```

- `candidate` is the version to install, priorities applied.
- `update` is present when the update plan takes the package (`from` is the lock's version). `held` is true when an
  archive has a version newer than the lock's that the plan does not take (a pin, or a requirement no archive has).
  `incompat` is true when the candidate needs a newer editor than the one that ran the refresh.
- `downloads` is absent when MELPA's counts are not there or do not name the package.
- `skipped` names every entry the job could not use: a summary that is not text, or text that is not valid. The rest of
  the archive is kept.
- A reader ignores keys it does not know and refuses a `version` other than 1.

## Plugins

- **The hub:** `extensions::plugins::rows` turns the rows of the hub's last `plugins/list` look (`Plugins::last_rows`,
  memory only: no folder is read by a search) into rows `plugin:NAME`; `Cache::set_plugins` rebuilds the index only
  when they differ. State: the hub's `unapproved`, `changed`, `disabled`, `broken`; an approved plugin is `on` when
  `agents.plugins` (the global value) names it, else `off`. `signed` is `hash-approved` for those two. The list's
  Plugins section shows them by that id: the row's key and the id on its span are `plugin:NAME`
  (`extensions/the-list-names-plugins-by-id`).
