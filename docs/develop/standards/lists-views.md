# Lists and views

**The rule.** A drawing primitive (`glitnir::prim::Prim`: a quad, a ring, a sprite, a text run…) is built only by the
list and view layer. Everything else hands that layer what it shows (a document, a list's rows, the chrome's model) and
gets frames back; it never assembles pixels' recipes itself. The owner is `glitnir` for now; the Living Document UI
moves the row to `mynd`, the view builder, when it lands.

**Checked by.** The scanner's `prim-outside-owner` rule (`cargo xtask standards`): a `Prim` variant named in an
expression (`Prim::Quad { … }`, through a `use … as`, a `type` alias or a glob import too) outside the owner is a
finding. Naming the type (`&[Prim]` in a signature) is allowed. The conformance test is
`crates/ui/glitnir/tests/conformance.rs`.

**Doing it right.** The app commits frames of layers (`glitnir::layer::Frame`): each layer's committed scene, its
damage and its properties. The scene is the owner's; the app's loop never builds what goes into it.

**Why.** One place decides how a view becomes primitives, so damage, scale and the look are kept by one layer and the
app cannot draw around it.
