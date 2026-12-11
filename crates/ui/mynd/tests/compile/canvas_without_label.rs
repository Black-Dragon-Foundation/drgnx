//! A canvas's label is required: its accessible text is the first argument, so a canvas without one does not compile.

fn main() {
    let mut docs = mynd::Documents::new();
    docs.register("graph", |ui, _| {
        ui.canvas(move |_r: &mynd::Rd, _pen: &mut mynd::spatial::Pen| {});
        Ok(())
    });
}
