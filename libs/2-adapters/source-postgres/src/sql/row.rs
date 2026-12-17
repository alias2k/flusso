//! Parameters as bound and columns as read.

use std::error::Error;
use std::fmt;

use tokio_postgres::Row;
use tokio_postgres::row::RowIndex;
use tokio_postgres::types::{FromSql, ToSql, Type};

use super::error::SqlError;

/// One parameter, with the type Postgres is told it has. Every parameter is
/// declared, so a statement never depends on what Postgres infers.
pub(crate) type Bind<'a> = (&'a (dyn ToSql + Sync), Type);

/// A column's bytes as Postgres sent them, in binary format, whatever its
/// type; `None` for `NULL`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawValue<'a> {
    pub(crate) bytes: Option<&'a [u8]>,
}

impl<'a> FromSql<'a> for RawValue<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self { bytes: Some(raw) })
    }

    fn from_sql_null(_: &Type) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self { bytes: None })
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// Column `column` of `row`, by position or by name, as `T`.
///
/// # Errors
///
/// `SqlError::Driver` when there is no such column, or its type or a `NULL`
/// cannot be read as `T`.
pub(crate) fn get<'r, T: FromSql<'r>>(
    row: &'r Row,
    column: impl RowIndex + fmt::Display,
) -> Result<T, SqlError> {
    row.try_get(column).map_err(SqlError::Driver)
}

/// The position of the column named `name`, the first if several share it.
pub(crate) fn position(row: &Row, name: &str) -> Option<usize> {
    row.columns()
        .iter()
        .position(|column| column.name() == name)
}

/// Column `column`'s bytes and its type.
///
/// # Errors
///
/// `SqlError::Driver` when there is no such column.
pub(crate) fn raw(row: &Row, column: usize) -> Result<(RawValue<'_>, &Type), SqlError> {
    let value = get(row, column)?;
    let ty = row
        .columns()
        .get(column)
        .map(tokio_postgres::Column::type_)
        .ok_or(SqlError::NoRow)?;
    Ok((value, ty))
}

#[cfg(test)]
mod tests;
