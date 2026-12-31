//! The fold commands and the folds' one writer (docs/develop/display.md).
//!
//! The folds of a pane are `skjal::View.folds`: anchor ranges, the one store. This module is the one place that writes
//! them. The model (`hlidskjalf`) finds the blocks that can fold (from the pack's `folds.scm`, else by indentation) and is
//! told the hidden ranges after each change, so it is derived from the view and never a second truth. A command's handler
//! returns its action; `apply` runs it, on any document, a read-only one too: folding changes no text and calls no hub
//! method.

use hlidskjalf::{Fold, Model};
use serde_json::{Value, json};
use skjal::View;
use vefr::Buffer;

/// What a fold command asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldAction {
    /// Fold the block at the cursor with the blocks inside it, or unfold it with them when it is folded.
    Toggle,
    /// Fold the block at the cursor, or unfold it: only the one way.
    Close,
    Open,
    /// Fold every block.
    All,
    /// Unfold every block.
    None,
}

impl FoldAction {
    fn value(self) -> Value {
        let what = match self {
            FoldAction::Toggle => "toggle",
            FoldAction::Close => "close",
            FoldAction::Open => "open",
            FoldAction::All => "all",
            FoldAction::None => "none",
        };
        json!({ "fold": what })
    }

    /// The action a fold command's handler returned.
    pub fn parse(v: &Value) -> villa::Result<FoldAction> {
        match v["fold"].as_str() {
            Some("toggle") => Ok(FoldAction::Toggle),
            Some("close") => Ok(FoldAction::Close),
            Some("open") => Ok(FoldAction::Open),
            Some("all") => Ok(FoldAction::All),
            Some("none") => Ok(FoldAction::None),
            _ => Err(villa::Error::invalid("A fold action names no fold.")),
        }
    }
}

/// Run the fold command ID on REGISTRY, as the user: the action it asks for.
pub fn run(registry: &bod::Registry, id: &str) -> villa::Result<FoldAction> {
    let v = registry.run(id, Value::Null, &mut bod::Cx::user())?;
    FoldAction::parse(&v)
}

/// The model of BUF for folding: its blocks come from the pack's folds, or by indentation where there are none.
pub fn model(buf: &Buffer, tab_width: u32) -> villa::Result<Model> {
    let mut m = Model::build(buf, tab_width);
    m.set_derived_folds(true, None)?;
    Ok(m)
}

/// Runs ACT with the cursor at char AT: changes VIEW's folds, then tells MODEL the hidden ranges.
pub fn apply(
    b: &saman::Blocking,
    act: FoldAction,
    buf: &Buffer,
    view: &mut View,
    model: &mut Model,
    at: usize,
) -> villa::Result<()> {
    match act {
        FoldAction::None => view.folds.clear(),
        FoldAction::All => {
            view.folds.clear();
            let mut blocks: Vec<Fold> = model.folds(b, 0, u64::MAX).copied().collect();
            blocks.sort_by_key(|g| (g.beg, std::cmp::Reverse(g.end)));
            for f in blocks {
                fold_block(buf, view, &f);
            }
        }
        FoldAction::Toggle | FoldAction::Close | FoldAction::Open => {
            if let Some(f) = model.fold_at(b, at as u64) {
                let head = head_end(buf, &f);
                let folded = view.folds.ranges(buf)?.contains(&(head, f.end as usize));
                if folded && act != FoldAction::Close {
                    // the block and every block inside it
                    view.folds.remove_within(buf, head, f.end as usize)?;
                } else if !folded && act != FoldAction::Open {
                    let mut inside: Vec<Fold> = model
                        .folds(b, f.beg, f.end)
                        .filter(|g| g.beg >= f.beg && g.end <= f.end)
                        .copied()
                        .collect();
                    // the outer block first, then the blocks inside it, in text order
                    inside.sort_by_key(|g| (g.beg, std::cmp::Reverse(g.end)));
                    for g in inside {
                        fold_block(buf, view, &g);
                    }
                }
            }
        }
    }
    tell(buf, view, model)
}

/// After the buffer changed: drops the folds whose first line changed, moves the others with their anchors, and tells
/// MODEL the hidden ranges.
pub fn reload(buf: &Buffer, view: &mut View, model: &mut Model) -> villa::Result<()> {
    view.folds.drop_edited(buf)?;
    view.folds.rebase(buf)?;
    tell(buf, view, model)
}

/// The end of the first line of block F: the view's fold starts there, so the head line stays visible.
fn head_end(buf: &Buffer, f: &Fold) -> usize {
    let beg = f.beg as usize;
    buf.line_chars(buf.line_of_char(beg)).map_or(beg, |l| l.end)
}

fn fold_block(buf: &Buffer, view: &mut View, f: &Fold) {
    let (from, to) = (head_end(buf, f), f.end as usize);
    if from < to {
        view.folds.fold(buf, from, to);
    }
}

/// The model hides what the view folds: it holds no fold of its own.
fn tell(buf: &Buffer, view: &View, model: &mut Model) -> villa::Result<()> {
    let hidden: Vec<(u64, u64)> = view
        .folds
        .ranges(buf)?
        .into_iter()
        .map(|(a, b)| (a as u64, b as u64))
        .collect();
    model.set_hidden(&hidden);
    Ok(())
}

fn action(a: FoldAction) -> villa::Result<Value> {
    Ok(a.value())
}

bod::command! {
    id: "fold.toggle",
    title: "Fold or unfold the block",
    doc: "Fold the block at the cursor with the blocks inside it, or unfold it with them when it is folded. It works on a read-only document.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| action(FoldAction::Toggle),
}

bod::command! {
    id: "fold.close",
    title: "Fold the block",
    doc: "Fold the block at the cursor with the blocks inside it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(FoldAction::Close),
}

bod::command! {
    id: "fold.open",
    title: "Unfold the block",
    doc: "Unfold the block at the cursor with the blocks inside it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| action(FoldAction::Open),
}

bod::command! {
    id: "fold.all",
    title: "Fold every block",
    doc: "Fold every block of the document. It works on a read-only document.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    group: bod::Group::at(bod::Menu::View, 3, 1).short("Fold all"),
    handler: |_cx, _args| action(FoldAction::All),
}

bod::command! {
    id: "fold.none",
    title: "Unfold every block",
    doc: "Unfold every block of the document. It works on a read-only document.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    group: bod::Group::at(bod::Menu::View, 3, 2).short("Unfold all"),
    handler: |_cx, _args| action(FoldAction::None),
}
