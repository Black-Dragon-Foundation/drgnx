//! The builder in Luau: the `ui` a document, a presentation or a nested block's function is given. Each build gets a
//! `ui` table of its own over the Rust [`Ui`] it builds with; a `ui` used after its build, or inside a nested one,
//! raises. A function where a value is expected is a formula, a string or a number a static value, a table the options.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use kvardi::Lp;
use mlua::{Function, MultiValue, Table, Value};
use tafl::{AnyList, AnyObj, Stage};

use super::proxy::{Ctx, Handle, StateH, message};
use super::types::{Pred, Query};
use crate::block::{Role, Size, Style};
use crate::form::{Form, Level};
use crate::link::Site;
use crate::spatial::Pen;
use crate::ui::{BlockRef, Ui};
use crate::value::Icon;
use crate::view::{Deco, ExcerptsModel, RangeFn, Source, ViewModel};

/// The registry key of the function that makes a `ui` table from a build's dispatcher.
pub(crate) const MAKE_UI: &str = "drgnx.make_ui";

/// The `ui` table's methods; each calls the build's dispatcher with its name.
pub(crate) const MAKE_UI_SRC: &str = r#"
local d = ...
local t = {}
for _, n in ipairs({ "text", "label", "heading", "input", "row", "column", "card", "spacer", "list", "each",
    "show", "state", "shared", "match", "filter", "canvas", "when", "button", "icon_button", "stack", "split", "view",
    "excerpts", "minimap", "icon", "switch", "field", "items", "embed", "keycap", "list_row", "section", "notice",
    "pane_head", "strip", "room" }) do
  t[n] = function(...) return d(n, ...) end
end
return t
"#;

/// The most items `ui.filter` runs a Luau function over: past it, `ui.match` (native) is the way.
pub(crate) const FILTER_MAX: usize = 10_000;

fn err(m: impl Into<String>) -> mlua::Error {
    mlua::Error::runtime(m.into())
}

/// Run Luau function F with a `ui` over UI, then ARGS. What F built stays built when it fails part way.
pub(crate) fn build(
    ctx: &Rc<Ctx>,
    ui: &mut Ui,
    f: &Function,
    args: Vec<Value>,
) -> mlua::Result<()> {
    let cell = RefCell::new(ui);
    ctx.vm.scope(|s| {
        let d = s.create_function(|_, (name, rest): (String, MultiValue)| {
            let mut g = cell.try_borrow_mut().map_err(|_| {
                err("an outer `ui` was used inside a nested build: use the `ui` the function is given")
            })?;
            call(ctx, &mut g, &name, rest.into_iter().collect())
        })?;
        let make: Function = ctx.vm.named_registry_value(MAKE_UI)?;
        let t: Table = make.call(d)?;
        let all: MultiValue = std::iter::once(Value::Table(t)).chain(args).collect();
        f.call::<()>(all)
    })
}

/// A build whose error has nowhere to go but the log (a list's item, a branch, a presentation, built later).
pub(crate) fn build_later(ctx: &Rc<Ctx>, ui: &mut Ui, f: &Function, args: Vec<Value>) {
    if let Err(e) = build(ctx, ui, f, args) {
        let m = message(&e);
        tracing::warn!("a Luau build failed: {m}");
        ctx.note(format!("A build failed: {m}"));
    }
}

/// F's blocks under the block NEST makes (a row, a column, a card): its error comes back to the caller.
fn nested(
    ctx: &Rc<Ctx>,
    f: &Function,
    nest: impl FnOnce(&mut dyn FnMut(&mut Ui)),
) -> mlua::Result<()> {
    let failed: Cell<Option<mlua::Error>> = Cell::new(None);
    nest(&mut |ui: &mut Ui| {
        if let Err(e) = build(ctx, ui, f, Vec::new()) {
            failed.set(Some(e));
        }
    });
    failed.into_inner().map_or(Ok(()), Err)
}

/// The function among ARGS.
fn func(args: &[Value], what: &str) -> mlua::Result<Function> {
    args.iter()
        .find_map(|v| match v {
            Value::Function(f) => Some(f.clone()),
            _ => None,
        })
        .ok_or_else(|| err(format!("`ui.{what}` needs a function")))
}

/// The options table among ARGS (a table that is not a proxy), after position FROM.
fn opts(args: &[Value], from: usize) -> Option<Table> {
    args.iter().skip(from).find_map(|v| match v {
        // a proxy has a metatable; an options table has none
        Value::Table(t) if t.metatable().is_none() => Some(t.clone()),
        _ => None,
    })
}

/// The handle behind argument I.
fn handle(ctx: &Ctx, args: &[Value], i: usize, what: &str) -> mlua::Result<Handle> {
    match args.get(i) {
        Some(Value::Table(t)) => ctx.handle(t, None),
        _ => None,
    }
    .ok_or_else(|| {
        err(format!(
            "`ui.{what}`'s argument {} is not a model value",
            i + 1
        ))
    })
}

fn list_arg(ctx: &Ctx, args: &[Value], what: &str) -> mlua::Result<AnyList> {
    match handle(ctx, args, 0, what)? {
        Handle::List(l) => Ok(l),
        _ => Err(err(format!("`ui.{what}` needs a collection"))),
    }
}

fn obj_arg(ctx: &Ctx, args: &[Value], what: &str) -> mlua::Result<AnyObj> {
    match handle(ctx, args, 0, what)? {
        Handle::Obj(o) => Ok(o),
        _ => Err(err(format!("`ui.{what}` needs an object"))),
    }
}

/// V as text, as Luau's `tostring` gives a string or a number.
pub(crate) fn text_of(v: Value) -> mlua::Result<String> {
    match v {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Integer(n) => Ok(n.to_string()),
        Value::Boolean(b) => Ok(b.to_string()),
        other => Err(err(format!(
            "a text function returned {}, not a string",
            other.type_name()
        ))),
    }
}

fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Nil | Value::Boolean(false))
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => Some(*n),
        Value::Integer(n) => Some(*n as f64),
        _ => None,
    }
}

fn size(v: &Value) -> mlua::Result<Size> {
    if let Some(n) = num(v) {
        return Ok(Size::Fixed(Lp(n as f32)));
    }
    match v {
        Value::String(s) if &*s.to_str()? == "fill" => Ok(Size::Fill(1.0)),
        Value::String(s) if &*s.to_str()? == "fit" => Ok(Size::Fit),
        // `{ fill = 2 }`: a share of what the track has left (a plain "fill" is a share of 1)
        Value::Table(t) => match t.raw_get::<Option<f64>>("fill")? {
            Some(w) if w > 0.0 => Ok(Size::Fill(w as f32)),
            _ => Err(err(
                "a size table is `{ fill = weight }`, with a weight over 0",
            )),
        },
        _ => Err(err(
            "a size is a number of logical px, \"fill\", \"fit\" or `{ fill = weight }`",
        )),
    }
}

/// The options O on block B (`level` is the card's own).
fn apply(ctx: &Ctx, b: &mut BlockRef, o: Option<Table>) -> mlua::Result<()> {
    let Some(o) = o else { return Ok(()) };
    // `press = "cmd"` and `arg = obj`: a click on the block runs the command on the object
    let press: Option<String> = o.raw_get("press")?;
    if let Some(cmd) = press {
        let arg = match o.raw_get::<Value>("arg")? {
            Value::Table(t) => match ctx.handle(&t, None) {
                Some(Handle::Obj(x)) => Some(x),
                _ => return Err(err("`arg` is not an object")),
            },
            _ => None,
        };
        b.press(&cmd, arg);
    }
    for pair in o.pairs::<String, Value>() {
        let (k, v) = pair?;
        let s = || -> mlua::Result<String> { text_of(v.clone()) };
        match k.as_str() {
            "level" | "press" | "arg" => {}
            "width" => {
                b.width(size(&v)?);
            }
            "height" => {
                b.height(size(&v)?);
            }
            "gap" => {
                b.gap(Lp(num(&v).ok_or_else(|| err("`gap` is a number"))? as f32));
            }
            "hint" => {
                b.hint(&s()?);
            }
            "label" => {
                b.label(&s()?);
            }
            "group" => {
                b.group(&s()?);
            }
            "tag" => {
                b.tag(&s()?);
            }
            "focused" => {
                if truthy(&v) {
                    b.focused();
                }
            }
            "max_rows" => {
                b.max_rows(num(&v).ok_or_else(|| err("`max_rows` is a number"))? as usize);
            }
            "drop" => {
                b.drop_order(num(&v).ok_or_else(|| err("`drop` is a number"))? as u32);
            }
            "glyph" => {
                b.glyph(num(&v).ok_or_else(|| err("`glyph` is a number"))? as f32);
            }
            "role" => {
                b.role(match s()?.as_str() {
                    "status" => Role::Status,
                    "heading" => Role::Heading,
                    "toolbar" => Role::Toolbar,
                    "group" => Role::Group,
                    "alert" => Role::Alert,
                    "button" => Role::Button,
                    r => return Err(err(format!("there is no role `{r}`"))),
                });
            }
            "style" => {
                b.style(match s()?.as_str() {
                    "normal" => Style::Normal,
                    "strong" => Style::Strong,
                    "muted" => Style::Muted,
                    "subtle" => Style::Subtle,
                    "code" => Style::Code,
                    "compare" => Style::Compare,
                    "heading" => Style::Heading,
                    "display" => Style::Display,
                    "italic" => Style::Italic,
                    "label" => Style::Label,
                    "medium" => Style::LabelMedium,
                    "name" => Style::LabelStrong,
                    "small" => Style::Small,
                    "section" => Style::Section,
                    st => return Err(err(format!("there is no style `{st}`"))),
                });
            }
            "pad" => {
                b.pad(pad(&v)?);
            }
            "center" => {
                if truthy(&v) {
                    b.centre();
                }
            }
            // a row with a name, a part beside it, room that stays free, and parts at its end
            "free_room" => {
                if truthy(&v) {
                    b.free_room();
                }
            }
            "wrap" => {
                if truthy(&v) {
                    b.wrap();
                }
            }
            // a text that a row may make narrower than its words, and the most of a row too narrow that it has
            "cut" => {
                if truthy(&v) {
                    b.cut();
                }
            }
            // a path: its folder is cut, and its last name stays whole
            "cut_folder" => {
                if truthy(&v) {
                    b.cut_folder();
                }
            }
            "share" => {
                b.share(num(&v).ok_or_else(|| err("`share` is a number"))? as f32);
            }
            // the most width of a block of a row
            "most" => {
                b.at_most(Lp(num(&v).ok_or_else(|| err("`most` is a number"))? as f32));
            }
            "flat" => {
                if truthy(&v) {
                    b.flat();
                }
            }
            // a button: the small one, the one beside the first, other words than its command's title, the cap of its key,
            // and a dot in the place of its icon
            "quiet" => {
                if truthy(&v) {
                    b.quiet();
                }
            }
            "cap" => {
                b.key_hint(&s()?);
            }
            "small" => {
                if truthy(&v) {
                    b.small();
                }
            }
            "words" => {
                b.words(&s()?);
            }
            "rest_dot" => {
                if truthy(&v) {
                    b.rest_dot();
                }
            }
            "rest_hidden" => {
                if truthy(&v) {
                    b.rest_hidden();
                }
            }
            "ring_width" => {
                b.ring_width(num(&v).ok_or_else(|| err("`ring_width` is a number"))? as f32);
            }
            "fill" => {
                b.fill(token(&v)?);
            }
            "ring" => {
                // `ring = "current"`: the block's own colour, where the theme has such rings (high contrast)
                if matches!(&v, Value::String(s) if s.to_str().is_ok_and(|s| s == "current")) {
                    b.ring_current();
                } else {
                    b.ring(token(&v)?);
                }
            }
            "round" => {
                b.round(token(&v)?);
            }
            "round_top" => {
                b.round_top(num(&v).ok_or_else(|| err("`round_top` is a number"))? as f32);
            }
            "mark_top" => {
                b.mark_top(token(&v)?);
            }
            "rule_below" => {
                b.rule_below(token(&v)?);
            }
            "gradient" => {
                b.gradient(token(&v)?);
            }
            "struck" => {
                if truthy(&v) {
                    b.struck();
                }
            }
            "autofocus" => {
                if truthy(&v) {
                    b.autofocus();
                }
            }
            "plain" => {
                if truthy(&v) {
                    b.plain();
                }
            }
            "head" => {
                if truthy(&v) {
                    b.head();
                }
            }
            "unseen" => {
                if truthy(&v) {
                    b.unseen();
                }
            }
            "through" => {
                if truthy(&v) {
                    b.through();
                }
            }
            "colour" => {
                b.colour(token(&v)?);
            }
            other => return Err(err(format!("there is no option `{other}`"))),
        }
    }
    Ok(())
}

/// The token a Luau option names (`fill = "panel"`, `round = "r-btn"`): the look's colours and radii a chrome uses.
fn token(v: &Value) -> mlua::Result<mot::Token> {
    use mot::Token as T;
    let Value::String(s) = v else {
        return Err(err("a token is a name, such as \"panel\" or \"r-btn\""));
    };
    let s = s.to_str()?;
    Ok(match &*s {
        "gap" => T::Gap,
        "editor" => T::Editor,
        "panel" => T::Panel,
        "raised" => T::Raised,
        "hover" => T::Hover,
        "sel" => T::Sel,
        "sel-quiet" => T::SelQuiet,
        "sel-holds" => T::SelHolds,
        "control" => T::Control,
        "fg" => T::Fg,
        "muted" => T::Muted,
        "subtle" => T::Subtle,
        "zero-count" => T::ZeroCount,
        "disabled" => T::Disabled,
        "border" => T::Border,
        "border-subtle" => T::BorderSubtle,
        "border-strong" => T::BorderStrong,
        "focus" => T::Focus,
        "accent" => T::Accent,
        "accent-fill" => T::AccentFill,
        "on-accent" => T::OnAccent,
        "ok" => T::Ok,
        "warn" => T::Warn,
        "error" => T::Error,
        "info" => T::Info,
        "attention" => T::Attention,
        "ok-tint" => T::OkTint,
        "warn-tint" => T::WarnTint,
        "error-tint" => T::ErrorTint,
        "info-tint" => T::InfoTint,
        "attention-tint" => T::AttentionTint,
        "attention-fg" => T::AttentionFg,
        "accent-tint" => T::AccentTint,
        "accent-fg" => T::AccentFg,
        "a1" => T::A1,
        "a2" => T::A2,
        "a3" => T::A3,
        "a4" => T::A4,
        "a5" => T::A5,
        "a6" => T::A6,
        "r-chip" => T::RChip,
        "r-btn" => T::RBtn,
        "r-pop" => T::RPop,
        "r-card" => T::RCard,
        other => return Err(err(format!("there is no token `{other}`"))),
    })
}

/// A padding: a number (every side), or `{ x = , y = }`, or `{ left = , top = , right = , bottom = }`.
fn pad(v: &Value) -> mlua::Result<crate::block::Pad> {
    if let Some(n) = num(v) {
        return Ok(crate::block::Pad::all(n as f32));
    }
    let Value::Table(t) = v else {
        return Err(err("`pad` is a number or a table of sides"));
    };
    let side = |k: &str| -> mlua::Result<Option<f32>> {
        Ok(t.raw_get::<Option<f64>>(k)?.map(|n| n as f32))
    };
    let (x, y) = (side("x")?, side("y")?);
    Ok(crate::block::Pad {
        left: side("left")?.or(x).unwrap_or(0.0),
        top: side("top")?.or(y).unwrap_or(0.0),
        right: side("right")?.or(x).unwrap_or(0.0),
        bottom: side("bottom")?.or(y).unwrap_or(0.0),
    })
}

fn level(o: &Option<Table>) -> mlua::Result<Level> {
    let Some(o) = o else {
        return Ok(Level::InBuffer);
    };
    match o.raw_get::<Option<String>>("level")?.as_deref() {
        None | Some("in-buffer") => Ok(Level::InBuffer),
        Some("raised") => Ok(Level::Raised),
        Some("overlay") => Ok(Level::Overlay),
        Some("modal") => Ok(Level::Modal),
        Some(l) => Err(err(format!("there is no level `{l}`"))),
    }
}

fn form(v: Option<&Value>) -> mlua::Result<Form> {
    let Some(Value::String(s)) = v else {
        return Ok(Form::Default);
    };
    Ok(match &*s.to_str()? {
        "default" => Form::Default,
        "row" => Form::Row,
        "tab" => Form::Tab,
        "chip" => Form::Chip,
        "field" => Form::Field,
        "gutter" => Form::Gutter,
        "inline" => Form::Inline,
        f => return Err(err(format!("there is no form `{f}`"))),
    })
}

/// The Luau module and line that called the function running now: the first frame with a line that is not the `ui`
/// table's own chunk (`MAKE_UI_SRC`, named `drgnx.ui`).
fn caller_site(vm: &mlua::Lua) -> Option<Site> {
    (1..16).find_map(|level| {
        vm.inspect_stack(level, |d| {
            let line = u32::try_from(d.current_line()?).ok()?;
            let src = d.source().source?;
            (src != "drgnx.ui").then(|| Site {
                module: src.as_ref().into(),
                line,
            })
        })
        .flatten()
    })
}

/// One `ui.NAME(ARGS)` of a build over UI: the blocks it adds record the line of the Luau call.
fn call(ctx: &Rc<Ctx>, ui: &mut Ui, name: &str, args: Vec<Value>) -> mlua::Result<MultiValue> {
    let before = std::mem::replace(&mut ui.tree.site, caller_site(&ctx.vm));
    let r = dispatch(ctx, ui, name, args);
    ui.tree.site = before;
    r
}

/// One `ui.NAME(ARGS)` of a build over UI.
fn dispatch(ctx: &Rc<Ctx>, ui: &mut Ui, name: &str, args: Vec<Value>) -> mlua::Result<MultiValue> {
    let none = || Ok(MultiValue::new());
    match name {
        "text" | "heading" | "label" => {
            let o = opts(&args, 1);
            let mut b = match args.first() {
                Some(Value::Function(f)) => {
                    let (c, f) = (ctx.clone(), f.clone());
                    let t =
                        move |r: &tafl::Rd| c.formula(r, || f.call::<Value>(()).and_then(text_of));
                    if name == "heading" {
                        ui.heading(t)
                    } else {
                        ui.text(t)
                    }
                }
                Some(v) => {
                    let s = text_of(v.clone())?;
                    if name == "heading" {
                        ui.heading(move |_| s.clone())
                    } else {
                        ui.label(&s)
                    }
                }
                None => return Err(err(format!("`ui.{name}` needs a function or a string"))),
            };
            apply(ctx, &mut b, o)?;
            none()
        }
        "keycap" => {
            let mut b = match args.first() {
                Some(Value::Function(f)) => {
                    let (c, f) = (ctx.clone(), f.clone());
                    ui.keycap_of(move |r: &tafl::Rd| {
                        c.formula(r, || f.call::<Value>(()).and_then(text_of))
                    })
                }
                Some(v) => ui.keycap(&text_of(v.clone())?),
                None => return Err(err("`ui.keycap` needs the key's name")),
            };
            apply(ctx, &mut b, opts(&args, 1))?;
            none()
        }
        "input" => {
            let field = match args.get(1) {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(err("`ui.input` needs a state table and a field's name")),
            };
            let s = match args.first() {
                Some(Value::Table(t)) => ctx.handle(t, Some(&field)),
                _ => None,
            };
            let Some(Handle::State(StateH::Str(s))) = s else {
                return Err(err(format!(
                    "`ui.input`: `{field}` is not a text field of a state table"
                )));
            };
            let mut b = ui.input(s);
            apply(ctx, &mut b, opts(&args, 2))?;
            none()
        }
        "row" | "column" | "card" | "stack" | "list_row" | "pane_head" | "strip" => {
            let f = func(&args, name)?;
            let o = opts(&args, 0);
            let lv = level(&o)?;
            let mut id = None;
            nested(ctx, &f, |inner| {
                let b = match name {
                    "row" => ui.row(|u| inner(u)),
                    "column" => ui.column(|u| inner(u)),
                    "stack" => ui.stack(|u| inner(u)),
                    "list_row" => ui.list_row(|u| inner(u)),
                    "pane_head" => ui.pane_head(|u| inner(u)),
                    "strip" => ui.strip(|u| inner(u)),
                    _ => ui.card(lv, |u| inner(u)),
                };
                id = Some(b.id());
            })?;
            if let Some(id) = id {
                apply(ctx, &mut ui.block(id), o)?;
            }
            none()
        }
        // a column that can hold other blocks at other widths: `room.wide` is how many of the widths it has reached
        "room" => {
            let steps = match args.first() {
                Some(Value::Table(t)) if t.metatable().is_none() => t
                    .sequence_values::<f64>()
                    .map(|n| n.map(|n| n as f32))
                    .collect::<mlua::Result<Vec<f32>>>()?,
                _ => return Err(err("`ui.room` needs a list of widths first")),
            };
            let f = func(&args, name)?;
            let mut built = Ok(());
            let id = ui
                .room(&steps, &[], |ui, now| {
                    built = ctx
                        .state(&[("wide".to_owned(), StateH::Room(now))])
                        .and_then(|room| build(ctx, ui, &f, vec![Value::Table(room)]));
                })
                .id();
            built?;
            apply(ctx, &mut ui.block(id), opts(&args, 1))?;
            none()
        }
        "section" => {
            let title = match args.first() {
                Some(v) => text_of(v.clone())?,
                None => return Err(err("`ui.section` needs a title")),
            };
            let mut b = ui.section_title(&title);
            apply(ctx, &mut b, opts(&args, 1))?;
            none()
        }
        "notice" => {
            let Some(Value::String(icon)) = args.first() else {
                return Err(err("`ui.notice` needs an icon's name, a tone and a text"));
            };
            let icon = icon.to_str()?.to_string();
            let icon = glitnir::icon::names()
                .find(|n| *n == icon)
                .ok_or_else(|| err(format!("there is no icon `{icon}`")))?;
            let tone = match args.get(1).map(|v| text_of(v.clone())).transpose()? {
                Some(t) if t == "info" => crate::kit::Tone::Info,
                Some(t) if t == "ok" => crate::kit::Tone::Ok,
                Some(t) if t == "warn" => crate::kit::Tone::Warn,
                Some(t) if t == "error" => crate::kit::Tone::Error,
                _ => return Err(err("a notice's tone is `info`, `ok`, `warn` or `error`")),
            };
            let Some(Value::Function(f)) = args.get(2) else {
                return Err(err("`ui.notice` needs a function that gives its text"));
            };
            let (c, f) = (ctx.clone(), f.clone());
            let text = move |r: &tafl::Rd| c.formula(r, || f.call::<Value>(()).and_then(text_of));
            let mut b = ui.notice(icon, tone, text);
            apply(ctx, &mut b, opts(&args, 3))?;
            none()
        }
        "split" => {
            let l = list_arg(ctx, &args, name)?;
            let pair = ctx.types.borrow().pair(l.ty()).ok_or_else(|| {
                err(format!(
                    "`ui.split`: the type `{}` is not an alignment (`expose_pairs`)",
                    l.ty()
                ))
            })?;
            let f = func(&args, name)?;
            let mut id = None;
            nested(ctx, &f, |inner| {
                id = Some(ui.split_any(l, pair, |u| inner(u)).id());
            })?;
            if let Some(id) = id {
                apply(ctx, &mut ui.block(id), opts(&args, 1))?;
            }
            none()
        }
        "button" => {
            let Some(Value::String(cmd)) = args.first() else {
                return Err(err("`ui.button` needs a command's id first"));
            };
            let cmd = cmd.to_str()?.to_string();
            let arg = match args.get(1) {
                Some(Value::Table(t)) if t.metatable().is_some() => match ctx.handle(t, None) {
                    Some(Handle::Obj(o)) => Some(o),
                    _ => return Err(err("`ui.button`'s argument is not an object")),
                },
                _ => None,
            };
            let mut b = ui.button_any(&cmd, arg);
            apply(ctx, &mut b, opts(&args, 1))?;
            none()
        }
        "icon" => {
            let Some(Value::String(name)) = args.first() else {
                return Err(err("`ui.icon` needs an icon's name"));
            };
            let name = name.to_str()?.to_string();
            let name = glitnir::icon::names()
                .find(|n| *n == name)
                .ok_or_else(|| err(format!("there is no icon `{name}`")))?;
            let mut b = ui.icon(move |_| Icon(name));
            apply(ctx, &mut b, opts(&args, 1))?;
            none()
        }
        "icon_button" => {
            let s = |i: usize| -> mlua::Result<String> {
                match args.get(i) {
                    Some(Value::String(s)) => Ok(s.to_str()?.to_string()),
                    _ => Err(err(
                        "`ui.icon_button` needs an icon, a label and a command's id",
                    )),
                }
            };
            let (icon, label, cmd) = (s(0)?, s(1)?, s(2)?);
            let icon = glitnir::icon::names()
                .find(|n| *n == icon)
                .ok_or_else(|| err(format!("there is no icon `{icon}`")))?;
            // an object after the command is what it runs on (`ui.icon_button("x", "Close", "window.close", title)`)
            let arg = match args.get(3) {
                Some(Value::Table(t)) if t.metatable().is_some() => match ctx.handle(t, None) {
                    Some(Handle::Obj(o)) => Some(o),
                    _ => return Err(err("`ui.icon_button`'s argument is not an object")),
                },
                _ => None,
            };
            // a control with no name is never built nameless: its command's title names it, and the problem is kept for
            // the caller (a load of the part refuses it; a later build says it in a notice)
            let label = if label.trim().is_empty() {
                ctx.note(format!(
                    "The icon button for `{cmd}` has no name: give `ui.icon_button` a label."
                ));
                ctx.title_of(&cmd)
            } else {
                label
            };
            let mut b = ui.icon_button_any(Icon(icon), &label, &cmd, arg);
            apply(ctx, &mut b, opts(&args, 3))?;
            none()
        }
        "view" | "excerpts" => {
            let o = obj_arg(ctx, &args, name)?;
            let src = if name == "view" {
                o.downcast::<ViewModel>().map(Source::View)
            } else {
                o.downcast::<ExcerptsModel>().map(Source::Excerpts)
            }
            .ok_or_else(|| {
                err(format!(
                    "`ui.{name}` needs a {name} object, not a {}",
                    o.ty()
                ))
            })?;
            let (mut read_only, mut decos) = (false, Vec::new());
            let rest = ctx.vm.create_table()?;
            if let Some(t) = opts(&args, 1) {
                for pair in t.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    match k.as_str() {
                        "read_only" => read_only = truthy(&v),
                        "decorate" => decos = decorations(ctx, &v)?,
                        _ => rest.raw_set(k, v)?,
                    }
                }
            }
            let mut b = ui.view_of(src);
            if read_only {
                b = b.read_only();
            }
            for (set, range, kind) in decos {
                b = b.decorate_any(set, range, kind);
            }
            let id = b.id();
            apply(ctx, &mut ui.block(id), Some(rest))?;
            none()
        }
        "minimap" => {
            let o = obj_arg(ctx, &args, name)?;
            let v = o
                .downcast::<ViewModel>()
                .ok_or_else(|| err(format!("`ui.minimap` needs a view, not a {}", o.ty())))?;
            if let Some(t) = opts(&args, 1) {
                for pair in t.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    match (k.as_str(), &v) {
                        ("at", Value::String(s)) if &*s.to_str()? == "right" => {}
                        _ => {
                            return Err(err(format!(
                                "`ui.minimap` takes `at = \"right\"` only, not `{k}`"
                            )));
                        }
                    }
                }
            }
            ui.minimap(v);
            none()
        }
        "spacer" => {
            ui.spacer();
            none()
        }
        "embed" => {
            let Some(Value::String(doc)) = args.first() else {
                return Err(err("`ui.embed` needs the name of a document"));
            };
            // a view that is not there is shown in its place, with the reason: never a blank card
            let name = doc.to_str()?.to_string();
            // the objects and collections after the name are the view's arguments, in order
            let mut given = crate::host::Args::new();
            for a in args.iter().skip(1) {
                let Value::Table(t) = a else {
                    return Err(err(
                        "`ui.embed` takes objects and collections after the name",
                    ));
                };
                given = match ctx.handle(t, None) {
                    Some(Handle::Obj(o)) => given.with_any_obj(o),
                    Some(Handle::List(l)) => given.with_any_list(l),
                    _ => {
                        return Err(err(
                            "`ui.embed`'s argument is not an object or a collection",
                        ));
                    }
                };
            }
            if let Err(e) = ui.embed_with(&name, &given) {
                tracing::warn!("the view `{name}` is not shown: {e}");
                ui.label(&format!("The view `{name}` is not shown: {e}"));
            }
            none()
        }
        "list" | "each" => {
            let l = list_arg(ctx, &args, name)?;
            let f = func(&args, name)?;
            let c = ctx.clone();
            let mut b = ui.each_any(l, name == "list", move |u, o| match c.obj(o) {
                Ok(p) => build_later(&c, u, &f, vec![Value::Table(p)]),
                Err(e) => tracing::warn!("a list item's proxy: {}", message(&e)),
            });
            apply(ctx, &mut b, opts(&args, 2))?;
            none()
        }
        "show" => {
            let o = obj_arg(ctx, &args, name)?;
            let fm = form(args.get(1))?;
            let mut b = ui.show_any(o, fm);
            apply(ctx, &mut b, opts(&args, 2))?;
            none()
        }
        "state" | "shared" => {
            let Some(Value::Table(init)) = args.first() else {
                return Err(err(format!(
                    "`ui.{name}` needs a table of fields and their first values"
                )));
            };
            let shared = name == "shared";
            let mut fields = Vec::new();
            for pair in init.pairs::<String, Value>() {
                let (k, v) = pair?;
                let h = match &v {
                    Value::String(s) => {
                        let s = s.to_str()?.to_string();
                        StateH::Str(if shared {
                            ui.state_shared(&k, s)
                        } else {
                            ui.state(&k, s)
                        })
                    }
                    Value::Boolean(b) => StateH::Bool(if shared {
                        ui.state_shared(&k, *b)
                    } else {
                        ui.state(&k, *b)
                    }),
                    v => match num(v) {
                        Some(n) => StateH::Num(if shared {
                            ui.state_shared(&k, n)
                        } else {
                            ui.state(&k, n)
                        }),
                        None => {
                            return Err(err(format!(
                                "the state field `{k}` is a {}: a state holds a string, a number or a boolean",
                                v.type_name()
                            )));
                        }
                    },
                };
                fields.push((k, h));
            }
            Ok(MultiValue::from_iter([Value::Table(ctx.state(&fields)?)]))
        }
        "match" => {
            let l = list_arg(ctx, &args, name)?;
            let field = match args.get(1) {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => {
                    return Err(err(
                        "`ui.match` needs a collection, a field's name and a query",
                    ));
                }
            };
            let ty = ctx
                .types
                .borrow()
                .get(l.ty())
                .ok_or_else(|| err(format!("the type `{}` is not exposed", l.ty())))?;
            let i = (ty.field)(&field)
                .ok_or_else(|| err(format!("`{}` has no field `{field}`", l.ty())))?;
            let key: Query = match args.get(2) {
                Some(Value::Function(f)) => {
                    let (c, f) = (ctx.clone(), f.clone());
                    Box::new(move |r: &tafl::Rd| {
                        c.formula(r, || f.call::<Value>(()).and_then(text_of))
                            .into()
                    })
                }
                Some(v) => {
                    let s: Arc<str> = text_of(v.clone())?.into();
                    Box::new(move |_: &tafl::Rd| s.clone())
                }
                None => Box::new(|_: &tafl::Rd| Arc::from("")),
            };
            let order = match args.get(3) {
                Some(Value::String(s)) => {
                    let name = s.to_str()?.to_string();
                    Some(
                        (ty.field)(&name)
                            .ok_or_else(|| err(format!("`{}` has no field `{name}`", l.ty())))?,
                    )
                }
                _ => None,
            };
            let out = (ty.matches)(ui.e, l, i, order, key)
                .ok_or_else(|| err("`ui.match`: the collection's type changed"))?;
            Ok(MultiValue::from_iter([Value::Table(ctx.list(out)?)]))
        }
        "filter" => {
            let l = list_arg(ctx, &args, name)?;
            let n = l.len_now(ui.e);
            if n > FILTER_MAX {
                return Err(err(format!(
                    "`ui.filter` runs Luau for every item: over 10,000 items (this one has {n}) use `ui.match`, which \
                     runs natively"
                )));
            }
            let f = func(&args, name)?;
            let ty = ctx
                .types
                .borrow()
                .get(l.ty())
                .ok_or_else(|| err(format!("the type `{}` is not exposed", l.ty())))?;
            let c = ctx.clone();
            let pred: Pred = Box::new(move |o: AnyObj, r: &tafl::Rd| {
                c.formula(r, || {
                    let p = c.obj(o)?;
                    f.call::<Value>(p).map(|v| truthy(&v))
                })
            });
            let out = (ty.filter)(ui.e, l, pred)
                .ok_or_else(|| err("`ui.filter`: the collection's type changed"))?;
            Ok(MultiValue::from_iter([Value::Table(ctx.list(out)?)]))
        }
        "canvas" => {
            let label = match args.first() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => {
                    return Err(err(
                        "`ui.canvas` needs its label first, an assistive technology's name for it: \
                         `ui.canvas(\"Graph\", function(pen) … end)`",
                    ));
                }
            };
            let f = func(&args, name)?;
            let c = ctx.clone();
            let mut b = ui.canvas(&label, move |r, pen| {
                c.formula(r, || draw(&c, &f, pen));
            });
            apply(ctx, &mut b, opts(&args, 2))?;
            none()
        }
        "when" => {
            let (Some(Value::Function(cond)), Some(Value::Function(f))) =
                (args.first(), args.get(1))
            else {
                return Err(err(
                    "`ui.when` needs a condition function and a build function",
                ));
            };
            let (c, cond, c2, f) = (ctx.clone(), cond.clone(), ctx.clone(), f.clone());
            ui.when(
                move |r| c.formula(r, || cond.call::<Value>(()).map(|v| truthy(&v))),
                move |u| build_later(&c2, u, &f, Vec::new()),
            );
            none()
        }
        "switch" => {
            let (Some(Value::Function(key)), Some(Value::Function(arm))) =
                (args.first(), args.get(1))
            else {
                return Err(err(
                    "`ui.switch` needs a key function and a build function: `ui.switch(function() return k end, function(ui, k) … end)`",
                ));
            };
            let (c, key, c2, arm) = (ctx.clone(), key.clone(), ctx.clone(), arm.clone());
            ui.switch(
                move |r| c.formula(r, || key.call::<Value>(()).and_then(text_of)),
                move |u, k: &String| match c2.vm.create_string(k) {
                    Ok(s) => build_later(&c2, u, &arm, vec![Value::String(s)]),
                    Err(e) => tracing::warn!("a switch's key: {}", message(&e)),
                },
            );
            none()
        }
        "items" => {
            // the objects of a collection now, as a Luau array: for a row or a column that a build writes out (a tab strip,
            // the centre's groups). It is not reactive: a build that uses it sits in a `ui.switch` whose key changes with
            // the collection.
            let l = list_arg(ctx, &args, "items")?;
            let slab = ui.slab;
            let read =
                ui.e.formula(slab, Stage::Formula, move |r| l.window(r, 0..l.len(r)));
            let t = ctx.vm.create_table()?;
            for (i, o) in ui.e.pull(read).into_iter().enumerate() {
                t.raw_set(i + 1, Value::Table(ctx.obj(o)?))?;
            }
            Ok(MultiValue::from_iter([Value::Table(t)]))
        }
        "field" => {
            // a read of one field at build time, for a handle (an object or a collection) a nested block is made from:
            // a proxy is otherwise read only inside a formula. It is not reactive: a change of the field is a new build.
            let Some(Value::String(name)) = args.get(1) else {
                return Err(err("`ui.field` needs an object and a field's name"));
            };
            let name = name.to_str()?.to_string();
            let o = obj_arg(ctx, &args, "field")?;
            let ty = ctx
                .types
                .borrow()
                .get(o.ty())
                .ok_or_else(|| err(format!("the type `{}` is not exposed", o.ty())))?;
            let slab = ui.slab;
            let f = name.clone();
            let read = ui.e.formula(slab, Stage::Formula, move |r| {
                (ty.read)(r, o.model_ref(), &f)
            });
            match ui.e.pull(read) {
                Some(d) => Ok(MultiValue::from_iter([ctx.to_lua(d)?])),
                None => Err(err(format!("`{}` has no field `{name}`", o.ty()))),
            }
        }
        other => Err(err(format!("there is no `ui.{other}`"))),
    }
}

/// A view's `decorate` option V: a list of `{ set, kind }`, each set a collection of a decoration type
/// (`expose_ranged`), each kind a [`Deco`]'s name.
fn decorations(ctx: &Ctx, v: &Value) -> mlua::Result<Vec<(AnyList, RangeFn, Deco)>> {
    let Value::Table(t) = v else {
        return Err(err("`decorate` is a list of `{ set, kind }`"));
    };
    let mut out = Vec::new();
    for entry in t.sequence_values::<Table>() {
        let entry = entry?;
        let set = match entry.raw_get::<Value>(1)? {
            Value::Table(s) => match ctx.handle(&s, None) {
                Some(Handle::List(l)) => l,
                _ => return Err(err("a decoration's set is not a collection")),
            },
            _ => return Err(err("a decoration is `{ set, kind }`")),
        };
        let kind = match entry.raw_get::<Option<String>>(2)?.as_deref() {
            Some("selection") => Deco::Selection,
            Some("match") => Deco::Match,
            Some("current_line") => Deco::CurrentLine,
            Some("added") => Deco::Added,
            Some("removed") => Deco::Removed,
            Some("cursor") => Deco::Cursor,
            Some("link") => Deco::Link,
            Some("presented") => Deco::Presented,
            k => return Err(err(format!("there is no decoration kind `{k:?}`"))),
        };
        let range = ctx.types.borrow().range(set.ty()).ok_or_else(|| {
            err(format!(
                "the type `{}` is not a decoration's (`expose_ranged`)",
                set.ty()
            ))
        })?;
        out.push((set, range, kind));
    }
    Ok(out)
}

/// Run draw function F with a pen over PEN: `pen.rect(x, y, w, h, opts)`, `pen.circle(x, y, r, opts)`,
/// `pen.line(x1, y1, x2, y2, opts)`; `opts.present` is the object the shape presents.
fn draw(ctx: &Rc<Ctx>, f: &Function, pen: &mut Pen) -> mlua::Result<()> {
    let cell = RefCell::new(pen);
    ctx.vm.scope(|s| {
        let shape = |kind: &'static str| {
            let cell = &cell;
            s.create_function(move |_, args: MultiValue| {
                let a: Vec<Value> = args.into_iter().collect();
                let n = |i: usize| {
                    a.get(i)
                        .and_then(num)
                        .map(|v| Lp(v as f32))
                        .unwrap_or(Lp(0.0))
                };
                let present = a.iter().find_map(|v| match v {
                    Value::Table(t) if t.metatable().is_none() => {
                        t.raw_get::<Option<Table>>("present").ok().flatten()
                    }
                    _ => None,
                });
                let mut p = cell.try_borrow_mut().map_err(|_| err("the pen is busy"))?;
                let s = match kind {
                    "rect" => p.rect((n(0), n(1)), (n(2), n(3))),
                    "circle" => p.circle((n(0), n(1)), n(2)),
                    _ => p.line((n(0), n(1)), (n(2), n(3))),
                };
                if let Some(Handle::Obj(o)) = present.and_then(|t| ctx.handle(&t, None)) {
                    s.present_any(o);
                }
                Ok(())
            })
        };
        let t = ctx.vm.create_table()?;
        for k in ["rect", "circle", "line"] {
            t.raw_set(k, shape(k)?)?;
        }
        f.call::<()>(t)
    })
}
