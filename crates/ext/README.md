# crates/ext: the extension API and its hosts

An extension adds commands, keys and documents to the editor. It is a WebAssembly component or a Luau script. Both
hosts serve one API. An extension gets no files, no processes and no network.

- `mal` (*mál*, speech): the API as one WIT package (`drgnx.wit`, `drgnx:api`) and the names of the rights.
- `mal-gen`: makes the bindings of both hosts from the WIT. Nothing is bound by hand.
- `sattr` (*sáttr*, an agreement): the two hosts, the editor's side of each function, the one place that judges a right,
  and the ports through which the editor gives documents, facts and rights. Its `fleet` gives each extension a thread
  of its own, started at the first call, and a bounded inbox.

The rules of the API are in [the extension API](../../docs/develop/standards/api-versioning.md).

The editor does not load extensions yet.

Planned licence: Apache-2.0 for the API and the Rust SDK, so extensions can use any licence. Until the audit is done,
every crate in this repository is GPL-3.0-or-later.
