//! Presentations: how a model type looks everywhere it is shown, in each form, and its menu of commands (the first
//! `default` runs on a click). The table maps a type's name to its current presentation; a later registration of the
//! same type replaces the earlier one (a Luau overlay wins while it is loaded, Task 12).

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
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
    /// The type that each name was registered for: two types of one name would take each other's objects.
    types: HashMap<&'static str, TypeId>,
    /// The names that two types claimed: nothing is drawn for them.
    clashed: HashSet<&'static str>,
}

impl Table {
    pub fn register<T: Model>(
        &mut self,
        form: impl Fn(&mut Ui, Obj<T>, Form) + 'static,
        c: Commands<T>,
    ) {
        // An object is known by its type's name alone (a Luau override and an agent's reference say the name), so
        // a second type of one name would be read as the first. A test or a developer's build stops here; a
        // release draws neither, and says so in the log.
        let of = *self.types.entry(T::TYPE).or_insert_with(TypeId::of::<T>);
        debug_assert!(
            of == TypeId::of::<T>(),
            "two model types are named {}: give one of them another name",
            T::TYPE
        );
        if of != TypeId::of::<T>() || self.clashed.contains(T::TYPE) {
            tracing::error!(
                name = T::TYPE,
                "two model types have one name: none is shown"
            );
            self.clashed.insert(T::TYPE);
            self.by_type.remove(T::TYPE);
            return;
        }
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

#[cfg(test)]
mod tests {
    //! test-pattern: table
    use super::*;

    mod one {
        tafl::model! { pub struct Twin { pub id: u64 } }
    }
    mod two {
        tafl::model! { pub struct Twin { pub id: u64 } }
    }

    // Catches: a view that reads the objects of another view's type of the same name, which ends the editor.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "two model types are named Twin")]
    fn a_second_type_of_one_name_is_refused_when_it_registers() {
        let mut table = Table::default();
        table.register::<one::Twin>(|_, _, _| {}, Commands::empty());
        table.register::<one::Twin>(|_, _, _| {}, Commands::empty());
        table.register::<two::Twin>(|_, _, _| {}, Commands::empty());
    }
}
