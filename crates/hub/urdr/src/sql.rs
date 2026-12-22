//! The SQL types of a lent call: the one way a crate other than urdr names them (store standard, `no-sqlite-dep`).
//!
//! A crate reads and writes its tables only through a connection that urdr lends for one call (`Handle::read`,
//! `Handle::write`, the graph writer's requests, `Owned`). The closure of that call names these types. A crate does
//! not depend on `rusqlite` itself, does not hold a `Connection` past the call (`no-raw-connection`), and sets no
//! pragma (`no-pragma`).

pub use rusqlite::types::{FromSql, FromSqlError, ToSqlOutput, Type, Value, ValueRef};
pub use rusqlite::{
    Connection, Error, OptionalExtension, Params, Result, Row, Rows, Statement, ToSql, Transaction,
    params, params_from_iter,
};

/// `rusqlite::types`, for a crate that names a type by its module path.
pub mod types {
    pub use rusqlite::types::{FromSql, FromSqlError, ToSqlOutput, Type, Value, ValueRef};
}
