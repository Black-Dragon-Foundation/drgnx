//! A two-step test schema `T` (base 1, target 3) and the files it opens.

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use urdr::schema::{By, Class, Install, NumberIn, Place, Refill, Root, Schema, Step, Up};

pub fn create() -> String {
    "create table a(x integer, y text default ''); create table b(z integer);".into()
}

/// Steps 2 and 3, both fine.
pub const GOOD: &[Step] = &[
    Step {
        to: 2,
        up: Up::Sql("alter table a add column y text default ''"),
        foreign_keys_off: false,
    },
    Step {
        to: 3,
        up: Up::Sql("create table b(z integer)"),
        foreign_keys_off: false,
    },
];

/// Step 3 fails.
pub const BAD: &[Step] = &[
    Step {
        to: 2,
        up: Up::Sql("alter table a add column y text default ''"),
        foreign_keys_off: false,
    },
    Step {
        to: 3,
        up: Up::Sql("insert into no_such_table values (1)"),
        foreign_keys_off: false,
    },
];

/// Only up to 2 (an older binary).
pub const OLD: &[Step] = &[Step {
    to: 2,
    up: Up::Sql("alter table a add column y text default ''"),
    foreign_keys_off: false,
}];

pub fn create_two() -> String {
    "create table a(x integer, y text default '');".into()
}

pub fn t(class: Class) -> Schema {
    with(class, GOOD, 1, create)
}

pub fn with(class: Class, steps: &'static [Step], base: u32, create: fn() -> String) -> Schema {
    Schema {
        file: "t.db",
        place: Place::One(Root::State, "t.db"),
        class,
        number: NumberIn::Meta,
        base,
        create,
        steps,
        refill: if class == Class::Derived {
            Refill::OwnerPass
        } else {
            Refill::Records
        },
    }
}

pub fn install(dir: &Path, by: By) -> Install {
    Install {
        commit: "test",
        backup_root: dir.join("backup"),
        log: urdr::schema::Log::default(),
        by,
    }
}

/// A file at number N with one row (x = 7), as a binary of that number wrote it, application id 0.
pub fn file_at(path: &Path, n: u32) {
    let c = Connection::open(path).unwrap();
    c.execute_batch("create table meta(key text primary key, value text not null)")
        .unwrap();
    c.execute(
        "insert into meta(key, value) values ('schema', ?1), ('instance', 'old')",
        [n.to_string()],
    )
    .unwrap();
    match n {
        1 => c.execute_batch("create table a(x integer);").unwrap(),
        2 => c
            .execute_batch("create table a(x integer, y text default '');")
            .unwrap(),
        _ => c
            .execute_batch(&format!("{} insert into a(x) values (0);", create()))
            .unwrap(),
    }
    if n < 9 {
        c.execute("insert into a(x) values (7)", []).unwrap();
    }
}

pub fn meta(path: &Path, key: &str) -> Option<String> {
    let c = urdr::open_readonly(path).unwrap();
    urdr::meta(&c, key).unwrap()
}

pub fn app_id(path: &Path) -> i32 {
    let c = urdr::open_readonly(path).unwrap();
    c.pragma_query_value(None, "application_id", |r| r.get(0))
        .unwrap()
}

pub fn rows(path: &Path) -> i64 {
    let c = urdr::open_readonly(path).unwrap();
    c.query_row("select count(*) from a", [], |r| r.get(0))
        .unwrap()
}

pub fn path_in(dir: &Path) -> PathBuf {
    dir.join("t.db")
}
