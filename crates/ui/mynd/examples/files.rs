//! The file list (spec §5.3): a filter field, a count, and every match in the File presentation.
use mynd::{Args, Commands, Documents, Obj, Present, Ui};
mynd::model! { pub struct File { pub name: std::sync::Arc<str> } }
impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}
pub fn files(ui: &mut Ui, args: &Args) -> villa::Result<()> {
    let all = args.list::<File>(0)?;
    let query = ui.state("query", String::new());
    let shown = ui.filter(all, move |f, r| f.name(r).contains(query.get(r).as_str()));
    ui.heading(move |r| format!("{} of {} files", shown.len(r), all.len(r)));
    ui.input(query).hint("Filter files");
    ui.list(shown, |ui, f| {
        ui.show(f);
    });
    Ok(())
}
pub fn main() {
    Documents::new().register("files", files);
}
