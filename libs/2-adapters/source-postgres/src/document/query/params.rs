//! The builder's parameters as the connection binds them: each value
//! declared as the type its statement's text names ([`bound_type`]) and sent
//! in that type's binary format, borrowed from the value, never copied.
//!
//! # Owns
//!
//! - [`Param`]: a [`GenericValue`] as a `ToSql`, refusing any type but its
//!   own.
//! - The refusals of a value no parameter holds (a null, a map, an array
//!   mixing kinds), before anything is sent.
//!
//! # Not here
//!
//! - Which type names a value: [`bound_type`], beside the casts that spell
//!   it into a text.
//! - Sending: `crate::sql::Pool`.
//!
//! ```text
//! params(&[Int(7), Array([BigInt(1), BigInt(2)])])  → [(7, int4), ({1,2}, int8[])]
//! params(&[Null])                                    → Err("cannot bind null or map …")
//! ```

use std::error::Error;

use bytes::BytesMut;
use kernel::GenericValue;
use source::{Result, SourceError};
use tokio_postgres::types::{IsNull, Kind, ToSql, Type};

use super::sql::{array_of, bound_type};
use crate::sql::Bind;

/// A parameter of a builder query: a value the statement's text already
/// types (`$n::<bound>::…`), bound in the binary format of the type it is
/// declared as.
#[derive(Debug)]
pub(in crate::document) struct Param<'a> {
    value: &'a GenericValue,
    ty: Type,
}

/// `values` as parameters, in order, each declared as [`bound_type`] names
/// it.
///
/// # Errors
///
/// `SourceError::Query` for a null or a map, an empty array, an array mixing
/// kinds, or an array holding a null, an array or a map.
pub(in crate::document) fn params(values: &[GenericValue]) -> Result<Vec<Param<'_>>> {
    values.iter().map(param).collect()
}

/// The parameters as the pool takes them.
pub(in crate::document) fn binds<'a>(params: &'a [Param<'a>]) -> Vec<Bind<'a>> {
    params
        .iter()
        .map(|param| (param as &(dyn ToSql + Sync), param.ty.clone()))
        .collect()
}

/// `value` as a parameter, declared as [`bound_type`] names it.
///
/// # Errors
///
/// As [`params`].
pub(in crate::document) fn param(value: &GenericValue) -> Result<Param<'_>> {
    if let GenericValue::Array(items) = value {
        return Ok(Param {
            value,
            ty: array_of(&element_type(items)?),
        });
    }
    let ty = bound_type(value)
        .ok_or_else(|| SourceError::Query("cannot bind null or map as a parameter".into()))?;
    Ok(Param { value, ty })
}

/// The one type every element of an array parameter is bound as.
fn element_type(items: &[GenericValue]) -> Result<Type> {
    let refused =
        || SourceError::Query("cannot bind null, array, or map in an array parameter".into());
    let Some(first) = items.first() else {
        return Err(SourceError::Query(
            "internal: an empty array parameter".into(),
        ));
    };
    let ty = bound_type(first).ok_or_else(refused)?;
    for item in items {
        let item_type = bound_type(item).ok_or_else(refused)?;
        if item_type != ty {
            return Err(SourceError::Query(
                "internal: an array parameter mixes kinds".into(),
            ));
        }
    }
    Ok(ty)
}

impl ToSql for Param<'_> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn Error + Sync + Send>> {
        match self.value {
            GenericValue::Bool(value) => value.to_sql(ty, out),
            GenericValue::SmallInt(value) => value.to_sql(ty, out),
            GenericValue::Int(value) => value.to_sql(ty, out),
            GenericValue::BigInt(value) => value.to_sql(ty, out),
            GenericValue::Float(value) => value.to_sql(ty, out),
            GenericValue::Double(value) => value.to_sql(ty, out),
            GenericValue::Decimal(value) => value.to_sql(ty, out),
            GenericValue::BigDecimal(value) => value.as_str().to_sql(ty, out),
            GenericValue::String(value) => value.as_str().to_sql(ty, out),
            GenericValue::Uuid(value) => value.to_sql(ty, out),
            GenericValue::Date(value) => value.to_sql(ty, out),
            GenericValue::Time(value) => value.to_sql(ty, out),
            GenericValue::Timestamp(value) => value.to_sql(ty, out),
            GenericValue::TimestampTz(value) => value.to_sql(ty, out),
            GenericValue::Bytes(value) => value.as_slice().to_sql(ty, out),
            GenericValue::Array(items) => {
                let Kind::Array(member) = ty.kind() else {
                    return Err(format!("an array parameter asked for as `{ty}`").into());
                };
                let elements: Vec<Param<'_>> = items
                    .iter()
                    .map(|value| Param {
                        value,
                        ty: member.clone(),
                    })
                    .collect();
                elements.as_slice().to_sql(ty, out)
            }
            GenericValue::Null | GenericValue::Map(_) => {
                Err("cannot bind null or map as a parameter".into())
            }
        }
    }

    /// Any type, so an array of parameters takes its elements: the check
    /// that a parameter is sent as its own type is
    /// [`to_sql_checked`](Self::to_sql_checked)'s.
    fn accepts(_: &Type) -> bool {
        true
    }

    fn to_sql_checked(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn Error + Sync + Send>> {
        if *ty != self.ty {
            return Err(format!(
                "a parameter declared as `{}` was asked for as `{ty}`",
                self.ty
            )
            .into());
        }
        self.to_sql(ty, out)
    }
}

#[cfg(test)]
mod tests;
