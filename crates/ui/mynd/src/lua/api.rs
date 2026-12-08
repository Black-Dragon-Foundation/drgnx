//! The builder in Luau: the `ui` a document, a presentation or a nested block's function is given. Each build gets a
//! `ui` table of its own over the Rust [`Ui`] it builds with; a `ui` used after its build, or inside a nested one,
//! raises. A function where a value is expected is a formula, a string or a number a static value, a table the options.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use kvardi::Lp;
use mlua::{Function, MultiValue, Table, Value};
use tafl::{AnyList, AnyObj};

use super::proxy::{Ctx, Handle, StateH, message};
use super::types::{Pred, Query};
use crate::block::{Role, Size, Style};
use crate::form::{Form, Level};
use crate::spatial::Pen;
use crate::ui::{BlockRef, Ui};

/// The registry key of the function that makes a `ui` table from a build's dispatcher.
pub(crate) const MAKE_UI: &str = "drgnx.make_ui";

/// The `ui` table's methods; each calls the build's dispatcher with its name.
pub(crate) const MAKE_UI_SRC: &str = r#"
local d = ...
local t = {}
for _, n in ipairs({ "text", "label", "heading", "input", "row", "column", "card", "spacer", "list", "each",
    "show", "state", "match", "filter", "canvas", "when" }) do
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
        tracing::warn!("a Luau build failed: {}", message(&e));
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
        _ => Err(err("a size is a number of logical px, \"fill\" or \"fit\"")),
    }
}

/// The options O on block B (`level` is the card's own).
fn apply(b: &mut BlockRef, o: Option<Table>) -> mlua::Result<()> {
    let Some(o) = o else { return Ok(()) };
    for pair in o.pairs::<String, Value>() {
        let (k, v) = pair?;
        let s = || -> mlua::Result<String> { text_of(v.clone()) };
        match k.as_str() {
            "level" => {}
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
            "role" => {
                b.role(match s()?.as_str() {
                    "status" => Role::Status,
                    "heading" => Role::Heading,
                    "toolbar" => Role::Toolbar,
                    "group" => Role::Group,
                    "alert" => Role::Alert,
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
                    "heading" => Style::Heading,
                    st => return Err(err(format!("there is no style `{st}`"))),
                });
            }
            other => return Err(err(format!("there is no option `{other}`"))),
        }
    }
    Ok(())
}

fn level(o: &Option<Table>) -> mlua::Result<Level> {
    let Some(o) = o else {
        return Ok(Level::InBuffer);
    };
    match o.raw_get::<Option<String>>("level")?.as_deref() {
        None | Some("in-buffer") => Ok(Level::InBuffer),
        Some("raised") => Ok(Level::Raised),
        Some("overlay") => Ok(Level::Overlay),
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

/// One `ui.NAME(ARGS)` of a build over UI.
fn call(ctx: &Rc<Ctx>, ui: &mut Ui, name: &str, args: Vec<Value>) -> mlua::Result<MultiValue> {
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
            apply(&mut b, o)?;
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
            apply(&mut b, opts(&args, 2))?;
            none()
        }
        "row" | "column" | "card" => {
            let f = func(&args, name)?;
            let o = opts(&args, 0);
            let lv = level(&o)?;
            let mut id = None;
            nested(ctx, &f, |inner| {
                let b = match name {
                    "row" => ui.row(|u| inner(u)),
                    "column" => ui.column(|u| inner(u)),
                    _ => ui.card(lv, |u| inner(u)),
                };
                id = Some(b.id());
            })?;
            if let Some(id) = id {
                apply(&mut ui.block(id), o)?;
            }
            none()
        }
        "spacer" => {
            ui.spacer();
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
            apply(&mut b, opts(&args, 2))?;
            none()
        }
        "show" => {
            let o = obj_arg(ctx, &args, name)?;
            let fm = form(args.get(1))?;
            let mut b = ui.show_any(o, fm);
            apply(&mut b, opts(&args, 2))?;
            none()
        }
        "state" => {
            let Some(Value::Table(init)) = args.first() else {
                return Err(err(
                    "`ui.state` needs a table of fields and their first values",
                ));
            };
            let mut fields = Vec::new();
            for pair in init.pairs::<String, Value>() {
                let (k, v) = pair?;
                let h = match &v {
                    Value::String(s) => StateH::Str(ui.state(&k, s.to_str()?.to_string())),
                    Value::Boolean(b) => StateH::Bool(ui.state(&k, *b)),
                    v => match num(v) {
                        Some(n) => StateH::Num(ui.state(&k, n)),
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
            let out = (ty.matches)(ui.e, l, i, key)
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
            apply(&mut b, opts(&args, 2))?;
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
        other => Err(err(format!("there is no `ui.{other}`"))),
    }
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
