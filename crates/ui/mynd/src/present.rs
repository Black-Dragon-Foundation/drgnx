//! Presentations: how a model type looks everywhere it is shown, in each form, and its menu of commands (the first
//! `default` runs on a click). The table maps a type's name to its current presentation; a later registration of the
//! same type replaces the earlier one (a Luau overlay wins while it is loaded, Task 12).

use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;

use bod::CommandId;
use tafl::{AnyObj, Model, Obj};

pub use crate::form::{Form, Level};
use crate::ui::Ui;

/// A model type's presentation.
pub trait Present: Model {
    /// The default form: how an object of this type looks everywhere.
    fn present(ui: &mut Ui, it: Obj<Self>);
    /// The type's menu: the first `default` runs on a click.
    fn commands(_c: &mut Commands<Self>) {}
    /// Other forms (row, tab, chip, field…); the default form unless the type says otherwise.
    fn form(ui: &mut Ui, it: Obj<Self>, _f: Form) {
        Self::present(ui, it)
    }
}

/// A type's menu: its commands in order, the default first when there is one.
pub struct Commands<T> {
    pub(crate) list: Vec<CommandId>,
    pub(crate) default: Option<CommandId>,
    pub(crate) user_only: bool,
    _t: PhantomData<fn() -> T>,
}

impl<T: Model> Commands<T> {
    /// An empty menu.
    pub fn empty() -> Self {
        Commands {
            list: Vec::new(),
            default: None,
            user_only: false,
            _t: PhantomData,
        }
    }

    /// C runs when an object of the type is clicked; it heads the menu.
    pub fn default(&mut self, c: &str) -> &mut Self {
        self.default = Some(CommandId::from(c));
        self.list.push(CommandId::from(c));
        self
    }

    /// C is on the menu.
    pub fn add(&mut self, c: &str) -> &mut Self {
        self.list.push(CommandId::from(c));
        self
    }

    /// No agent can name an object of the type: for a type whose objects hold what only the user may see.
    pub fn user_only(&mut self) -> &mut Self {
        self.user_only = true;
        self
    }
}

/// What builds an object in one of its type's forms.
pub(crate) type FormFn = Rc<dyn Fn(&mut Ui, AnyObj, Form)>;

/// A type's presentation as the table holds it.
#[derive(Clone)]
pub(crate) struct Entry {
    pub form: FormFn,
    pub menu: Vec<CommandId>,
    pub default: Option<CommandId>,
    pub user_only: bool,
}

/// The presentations by type name.
#[derive(Default)]
pub(crate) struct Table {
    pub by_type: HashMap<&'static str, Entry>,
}

impl Table {
    pub fn register<T: Model>(
        &mut self,
        form: impl Fn(&mut Ui, Obj<T>, Form) + 'static,
        c: Commands<T>,
    ) {
        let f = Rc::new(move |ui: &mut Ui, o: AnyObj, k: Form| {
            if let Some(it) = o.downcast::<T>() {
                form(ui, it, k);
            }
        });
        self.by_type.insert(
            T::TYPE,
            Entry {
                form: f,
                menu: c.list,
                default: c.default,
                user_only: c.user_only,
            },
        );
    }
}
