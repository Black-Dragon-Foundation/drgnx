# The UI kit's token table

**The rule.** Every colour and metric the UI draws with is a `mot::Token`. The tokens are listed in
`crates/std/mot/themes/tokens.toml` (the `Token` enum is generated from it), and each theme (`dark.toml`, `light.toml`,
`high-contrast.toml`: the approved look's tokens) gives every token a value. Code asks the theme.

**Doing it right.**

```rust
let theme = mot::Theme::load(&path)?;          // or Theme::builtin()
let bg = theme.colour(mot::Token::Panel);      // an Rgba
let row = theme.metric(mot::Token::Row);       // a kvardi::Lp (logical px)
```

A theme file is TOML: `schema = 1`, `name = "dark"` and a `[tokens]` table of `token = value` (`gap = "#0a0b0d"`,
`row = 26`). A token the table does not have, a colour given as a number (or the other way round), a token twice and a
token left out are errors that name the token. The header can also hold the fact `rings = "current"` (or `"none"`, the
default): the theme draws a hairline in its own colour around a tinted item, as high contrast does
(`Theme::current_rings`; `ring = "current"` in Luau). It is a fact of the theme, not a token: it is neither a colour
nor a length. Any other word is an error.

**In tests.** A test that needs a colour takes it from a token: `Theme::builtin()[0].colour(Token::X).to_argb()` (the
number Glitnir's `argb` fields hold). A test of the pixel arithmetic itself uses named bit patterns that are not
colours of the UI (premultiplied half-alpha, a shadow's alpha).

**Switching.** `skipan::ThemeSwitch` (not `mot`: the token table has no settings, so the crates under it may use the table; a layer row keeps `mot` off `skipan` and `toml_edit`) follows the setting `ui.theme` (through `skipan`): `poll()` applies a change and counts one
damage event for each switch that changes the theme (the UI redraws on it); an unrelated setting, or the same theme again,
counts none; a theme that does not exist is reported and the current one stays. The editor defines `ui.theme` in its
shipped table (`settings/defaults.toml`), and the switch defines it only when nothing has; a name that is no theme at the
start gives the default theme (`dark`). The editor's `App` holds the one switch and redraws every window on a change.

**Enforced by:** the scan rule `no-colour-literal` outside `mot`: `Rgba::new(…)`, `rgb(…)` and its kin with literal numbers,
a `0xRRGGBB[AA]` number given to a call, method, field, `let`, `const` or `static` whose name says colour, and a `"#rrggbb"`
string. Colour literals live in `themes/` only. Owner: `mot`. Conformance: `crates/std/mot/tests/conformance.rs`.

**Why.** A colour in a view is a colour no theme can change, and the high-contrast theme cannot reach it.
