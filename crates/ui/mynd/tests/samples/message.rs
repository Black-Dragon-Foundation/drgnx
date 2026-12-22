//! The agent message of spec §5.3 as a stream grows it: a heading, prose paragraphs (one block each, so a token touches
//! only the last), a code block with Copy and Apply, and a status line that the producer sets when a block completes
//! (so an assistive technology hears a completed block, never a token). The Luau form is `message.luau`.

use std::sync::Arc;

use mynd::{Args, Documents, InstanceId, Level, Obj, Placement, Present, Role, Style, Ui};
use tafl::{Engine, Origin, Splice};

mynd::model! {
    /// One paragraph of a reply.
    pub struct Para { pub text: Arc<str> }
}

mynd::model! {
    /// The code block of a reply.
    pub struct Snippet { pub code: Arc<str> }
}

mynd::model! {
    /// A reply: who wrote it, and the last block that completed (the line an assistive technology announces).
    pub struct Reply { pub author: Arc<str>, pub announce: Arc<str> }
}

impl Present for Para {
    fn present(ui: &mut Ui, p: Obj<Self>) {
        ui.text(move |r| p.text(r).to_string());
    }
}

impl Present for Snippet {
    fn present(ui: &mut Ui, c: Obj<Self>) {
        ui.text(move |r| c.code(r).to_string()).style(Style::Code);
        ui.row(|ui| {
            ui.button("snippet.copy", c).label("Copy");
            ui.button("snippet.apply", c).label("Apply");
        });
    }
}

/// The `reply` document: the reply, its paragraphs, its code block, in this order of arguments.
pub fn register(docs: &mut Documents) {
    docs.present::<Para>();
    docs.present::<Snippet>();
    docs.register("reply", |ui, a| {
        let who = a.obj::<Reply>(0)?;
        let parts = a.list::<Para>(1)?;
        let code = a.obj::<Snippet>(2)?;
        ui.card(Level::InBuffer, |ui| {
            ui.heading(move |r| who.author(r).to_string());
            ui.each(parts, |ui, p| {
                ui.show(p);
            });
            ui.show(code);
            ui.text(move |r| who.announce(r).to_string())
                .role(Role::Status);
        });
        Ok(())
    });
}

/// A reply of PARAS paragraphs (`line 0` …) and a code block, open at AT; its model objects.
pub struct Open {
    pub instance: InstanceId,
    pub reply: Obj<Reply>,
    pub paras: Vec<Obj<Para>>,
}

pub fn open(e: &mut Engine, docs: &mut Documents, paras: usize, at: Placement) -> Open {
    register(docs);
    let parts = e.list::<Para>();
    let (reply, code, objs) = e.write(Origin::Model, |w| {
        let reply = w.insert(Reply {
            author: Arc::from("agent"),
            announce: Arc::from(""),
        });
        let code = w.insert(Snippet {
            code: Arc::from("fn main() {}"),
        });
        let objs: Vec<Obj<Para>> = (0..paras)
            .map(|i| {
                w.insert(Para {
                    text: Arc::from(format!("line {i}")),
                })
            })
            .collect();
        parts.splice(
            w,
            Splice::Insert {
                after: None,
                items: objs.iter().map(|o| o.model_ref()).collect(),
            },
        );
        (reply, code, objs)
    });
    let instance = docs
        .open(
            e,
            "reply",
            Args::new().with_obj(reply).with_list(parts).with_obj(code),
            at,
        )
        .expect("open the reply");
    Open {
        instance,
        reply,
        paras: objs,
    }
}
