# Lists and views

**The rule.** A drawing primitive (`glitnir::prim::Prim`: a quad, a ring, a sprite, a text run…) is built only by the
list and view layer. Everything else hands that layer what it shows (a document, a list's rows, the chrome's model) and
gets frames back; it never assembles pixels' recipes itself. The owner is `mynd`, the documents' layer: its frame turns
blocks into display items (`docs/develop/ui.md`). `glitnir` is a co-owner: the compositor's own frames (the window's
cards and its shadow, `glitnir::frames`) are built there.

A list builds and lays out only the rows in view and one screen of overscan each side, however long its collection.
Its rows are placed from an anchor (an item's key and an offset), never from a pixel scroll position.

**Checked by.** The scanner's `prim-outside-owner` rule (`cargo xtask standards`): a `Prim` variant named in an
expression (`Prim::Quad { … }`, through a `use … as`, a `type` alias or a glob import too) outside the owners is a
finding. Naming the type (`&[Prim]` in a signature) is allowed. The conformance test is
`crates/ui/mynd/tests/lists_conformance.rs`: a list of 1,000,000 rows in a pane 60 rows high, scrolled to the middle,
builds at most 180 rows, places exactly 60 in view and runs at most 550 block layouts for the scroll.

**Doing it right.** The app commits frames of layers (`glitnir::layer::Frame`): each layer's committed scene, its
damage and its properties. `mynd::Documents::frame` gives the `Content` layer and a `Floating` layer per overlay card;
the app's loop never builds what goes into them.

**Why.** One place decides how a view becomes primitives, so damage, scale and the look are kept by one layer and the
app cannot draw around it.
