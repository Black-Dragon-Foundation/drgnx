//! The §5.3 samples in Rust: the file list, an agent's message, the palette and the status bar. Their Luau twins are
//! the `.luau` files beside this one.

use mynd::{Args, Level, Role, Style, Ui};

use super::models::{Command, File, Message, Segment};

pub fn files(ui: &mut Ui, a: &Args) -> villa::Result<()> {
    let all = a.list::<File>(0)?;
    let query = ui.state("query", String::new());
    let shown = ui.filter(all, move |f, r| f.name(r).contains(query.get(r).as_str()));
    ui.row(|ui| {
        ui.input(query).hint("Filter");
        ui.text(move |r| format!("{} of {} files", shown.len(r), all.len(r)))
            .role(Role::Status);
    });
    ui.list(shown, |ui, f| {
        ui.show(f);
        ui.text(move |r| f.dir(r).to_string()).style(Style::Muted);
    });
    Ok(())
}

pub fn message(ui: &mut Ui, a: &Args) -> villa::Result<()> {
    let m = a.obj::<Message>(0)?;
    ui.show(m);
    Ok(())
}

pub fn palette(ui: &mut Ui, a: &Args) -> villa::Result<()> {
    let cmds = a.list::<Command>(0)?;
    let q = ui.state("q", String::new());
    let hits = ui.filter(cmds, move |c, r| c.label(r).contains(q.get(r).as_str()));
    ui.card(Level::Overlay, |ui| {
        ui.input(q).hint("Type a command").focused();
        ui.list(hits, |ui, c| {
            ui.show(c);
        })
        .max_rows(12);
    })
    .width(kvardi::Lp(600.0));
    Ok(())
}

pub fn status_bar(ui: &mut Ui, a: &Args) -> villa::Result<()> {
    let s = |i| a.obj::<Segment>(i);
    let (branch, hub, cursor, language, notices) = (s(0)?, s(1)?, s(2)?, s(3)?, s(4)?);
    ui.row(|ui| {
        ui.show(branch).drop_order(3);
        ui.show(hub).drop_order(1);
        ui.spacer();
        ui.show(cursor).drop_order(4);
        ui.show(language).drop_order(2);
        ui.show(notices).drop_order(5);
    })
    .height(kvardi::Lp(24.0))
    .gap(kvardi::Lp(12.0));
    Ok(())
}
