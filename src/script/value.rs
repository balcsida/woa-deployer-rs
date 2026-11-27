//! Runtime values and the operators that act on them.

use std::fmt;

use crate::error::{Error, Result};
use crate::size::ByteSize;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// What a function returns when it returns nothing.
    Unit,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(String),
    Size(ByteSize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::And => "&&",
            BinaryOp::Or => "||",
        }
    }
}

impl Value {
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Unit => "nothing",
            Value::Bool(_) => "a boolean",
            Value::Int(_) => "an integer",
            Value::Double(_) => "a number",
            Value::Str(_) => "a string",
            Value::Size(_) => "a size",
        }
    }

    pub fn to_bool(&self) -> Result<bool> {
        match self {
            Value::Bool(b) => Ok(*b),
            other => Err(Error::msg(format!("expected a boolean but got {} ({other})", other.type_name()))),
        }
    }

    pub fn to_int(&self) -> Result<i64> {
        match self {
            Value::Int(i) => Ok(*i),
            Value::Double(d) if d.fract() == 0.0 && d.abs() < 9.0e15 => Ok(*d as i64),
            Value::Str(s) => s.trim().parse().map_err(|_| Error::msg(format!("expected an integer but got the string \"{s}\""))),
            other => Err(Error::msg(format!("expected an integer but got {} ({other})", other.type_name()))),
        }
    }

    pub fn to_f64(&self) -> Result<f64> {
        match self {
            Value::Int(i) => Ok(*i as f64),
            Value::Double(d) => Ok(*d),
            Value::Str(s) => {
                s.trim().replace(',', ".").parse().map_err(|_| Error::msg(format!("expected a number but got the string \"{s}\"")))
            }
            other => Err(Error::msg(format!("expected a number but got {} ({other})", other.type_name()))),
        }
    }

    pub fn to_size(&self) -> Result<ByteSize> {
        match self {
            Value::Size(s) => Ok(*s),
            Value::Str(s) => s.parse(),
            other => Err(Error::msg(format!("expected a size but got {} ({other})", other.type_name()))),
        }
    }

    fn as_number(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Double(d) => Some(*d),
            _ => None,
        }
    }

    pub fn not(&self) -> Result<Value> {
        Ok(Value::Bool(!self.to_bool()?))
    }

    pub fn binary(op: BinaryOp, left: &Value, right: &Value) -> Result<Value> {
        use BinaryOp::*;
        let mismatch =
            || Error::msg(format!("operator '{}' cannot be applied to {} and {}", op.symbol(), left.type_name(), right.type_name()));
        match op {
            And => Ok(Value::Bool(left.to_bool()? & right.to_bool()?)),
            Or => Ok(Value::Bool(left.to_bool()? | right.to_bool()?)),
            Add => match (left, right) {
                (Value::Int(a), Value::Int(b)) => a.checked_add(*b).map(Value::Int).ok_or_else(overflow),
                (Value::Size(a), Value::Size(b)) => a.checked_add(*b).map(Value::Size).ok_or_else(overflow),
                (Value::Str(a), b) if !matches!(b, Value::Unit) => Ok(Value::Str(format!("{a}{b}"))),
                (a, Value::Str(b)) if !matches!(a, Value::Unit) => Ok(Value::Str(format!("{a}{b}"))),
                _ => arithmetic(left, right, |a, b| a + b).ok_or_else(mismatch),
            },
            Sub => match (left, right) {
                (Value::Int(a), Value::Int(b)) => a.checked_sub(*b).map(Value::Int).ok_or_else(overflow),
                (Value::Size(a), Value::Size(b)) if a >= b => Ok(Value::Size(a.saturating_sub(*b))),
                (Value::Size(_), Value::Size(_)) => Err(Error::msg("subtracting these sizes would give a negative size")),
                _ => arithmetic(left, right, |a, b| a - b).ok_or_else(mismatch),
            },
            Mul => match (left, right) {
                (Value::Int(a), Value::Int(b)) => a.checked_mul(*b).map(Value::Int).ok_or_else(overflow),
                _ => arithmetic(left, right, |a, b| a * b).ok_or_else(mismatch),
            },
            Div => match (left, right) {
                (Value::Int(_), Value::Int(0)) => Err(Error::msg("division by zero")),
                (Value::Int(a), Value::Int(b)) => a.checked_div(*b).map(Value::Int).ok_or_else(overflow),
                _ => arithmetic(left, right, |a, b| a / b).ok_or_else(mismatch),
            },
            Eq | Ne => {
                let equal = match (left, right) {
                    (Value::Size(_), Value::Str(_)) | (Value::Str(_), Value::Size(_)) => left.to_size()? == right.to_size()?,
                    _ => match (left.as_number(), right.as_number()) {
                        (Some(a), Some(b)) => a == b,
                        _ if std::mem::discriminant(left) == std::mem::discriminant(right) => left == right,
                        _ => return Err(mismatch()),
                    },
                };
                Ok(Value::Bool(equal == (op == Eq)))
            }
            Lt | Le | Gt | Ge => {
                let ordering = match (left, right) {
                    (Value::Int(a), Value::Int(b)) => a.cmp(b),
                    // A size compared with a size string ("16GB") is a common script idiom.
                    (Value::Size(_), Value::Size(_) | Value::Str(_)) | (Value::Str(_), Value::Size(_)) => {
                        left.to_size()?.cmp(&right.to_size()?)
                    }
                    _ => match (left.as_number(), right.as_number()) {
                        (Some(a), Some(b)) => a.partial_cmp(&b).ok_or_else(mismatch)?,
                        _ => return Err(mismatch()),
                    },
                };
                Ok(Value::Bool(match op {
                    Lt => ordering.is_lt(),
                    Le => ordering.is_le(),
                    Gt => ordering.is_gt(),
                    _ => ordering.is_ge(),
                }))
            }
        }
    }
}

fn overflow() -> Error {
    Error::msg("arithmetic overflow")
}

fn arithmetic(left: &Value, right: &Value, f: impl Fn(f64, f64) -> f64) -> Option<Value> {
    Some(Value::Double(f(left.as_number()?, right.as_number()?)))
}

/// Text form used when a value is interpolated into a string. Booleans follow
/// .NET (`True`/`False`) because scripts were written against that.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Unit => Ok(()),
            Value::Bool(true) => f.write_str("True"),
            Value::Bool(false) => f.write_str("False"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Double(d) => write!(f, "{d}"),
            Value::Str(s) => f.write_str(s),
            Value::Size(s) => write!(f, "{s}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Value {
        Value::Str(text.into())
    }

    #[test]
    fn display_matches_what_scripts_expect() {
        assert_eq!(Value::Double(16.0).to_string(), "16");
        assert_eq!(Value::Double(16.5).to_string(), "16.5");
        assert_eq!(Value::Int(3).to_string(), "3");
        assert_eq!(Value::Bool(true).to_string(), "True");
        assert_eq!(Value::Size(ByteSize::from_gb(16)).to_string(), "16 GB");
    }

    #[test]
    fn sizes_compare_with_sizes_and_size_strings() {
        let small = Value::Size(ByteSize::from_gb(4));
        let big = Value::Size(ByteSize::from_gb(16));
        assert_eq!(Value::binary(BinaryOp::Lt, &small, &big).unwrap(), Value::Bool(true));
        assert_eq!(Value::binary(BinaryOp::Lt, &big, &s("4GB")).unwrap(), Value::Bool(false));
        assert_eq!(Value::binary(BinaryOp::Ge, &big, &s("16GB")).unwrap(), Value::Bool(true));
    }

    #[test]
    fn arithmetic_and_concatenation() {
        assert_eq!(Value::binary(BinaryOp::Add, &Value::Int(2), &Value::Int(3)).unwrap(), Value::Int(5));
        assert_eq!(Value::binary(BinaryOp::Div, &Value::Int(7), &Value::Int(2)).unwrap(), Value::Int(3));
        assert_eq!(Value::binary(BinaryOp::Mul, &Value::Int(2), &Value::Double(1.5)).unwrap(), Value::Double(3.0));
        assert_eq!(Value::binary(BinaryOp::Add, &s("Disk "), &Value::Int(3)).unwrap(), s("Disk 3"));
        assert!(Value::binary(BinaryOp::Div, &Value::Int(1), &Value::Int(0)).is_err());
    }

    #[test]
    fn mismatched_operands_are_errors_not_surprises() {
        assert!(Value::binary(BinaryOp::Lt, &s("a"), &s("b")).is_err());
        assert!(Value::binary(BinaryOp::And, &Value::Int(1), &Value::Bool(true)).is_err());
        assert!(Value::binary(BinaryOp::Eq, &Value::Bool(true), &Value::Int(1)).is_err());
        assert_eq!(Value::binary(BinaryOp::Eq, &s("a"), &s("a")).unwrap(), Value::Bool(true));
        assert_eq!(Value::binary(BinaryOp::Ne, &Value::Int(1), &Value::Double(1.0)).unwrap(), Value::Bool(false));
    }
}
