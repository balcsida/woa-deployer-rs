//! Byte sizes as the deployment scripts write them (`"100MB"`, `"16GB"`).
//!
//! The reference implementation parses these with the ByteSize 2.x .NET
//! library, where `KB`/`MB`/`GB` are decimal (powers of 1000) and
//! `KiB`/`MiB`/`GiB` are binary. This module follows the same convention so a
//! script asks for the same number of bytes here as it does there.

use std::fmt;
use std::str::FromStr;

use crate::error::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct ByteSize(pub u64);

const DECIMAL: [(&str, u64); 6] =
    [("PB", 1_000_000_000_000_000), ("TB", 1_000_000_000_000), ("GB", 1_000_000_000), ("MB", 1_000_000), ("KB", 1_000), ("B", 1)];

const BINARY: [(&str, u64); 5] = [("PIB", 1 << 50), ("TIB", 1 << 40), ("GIB", 1 << 30), ("MIB", 1 << 20), ("KIB", 1 << 10)];

impl ByteSize {
    pub const ZERO: ByteSize = ByteSize(0);

    pub const fn bytes(self) -> u64 {
        self.0
    }

    pub const fn from_mb(mb: u64) -> Self {
        ByteSize(mb * 1_000_000)
    }

    pub const fn from_mib(mib: u64) -> Self {
        ByteSize(mib << 20)
    }

    pub const fn from_gb(gb: u64) -> Self {
        ByteSize(gb * 1_000_000_000)
    }

    pub fn saturating_sub(self, other: ByteSize) -> ByteSize {
        ByteSize(self.0.saturating_sub(other.0))
    }

    pub fn checked_add(self, other: ByteSize) -> Option<ByteSize> {
        self.0.checked_add(other.0).map(ByteSize)
    }

    pub fn abs_diff(self, other: ByteSize) -> ByteSize {
        ByteSize(self.0.abs_diff(other.0))
    }
}

impl FromStr for ByteSize {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let trimmed = text.trim();
        let split = trimmed.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(trimmed.len());
        let (number, unit) = trimmed.split_at(split);
        let unit = unit.trim();
        if number.is_empty() {
            return Err(Error::msg(format!("'{text}' is not a size: it does not start with a number")));
        }
        if unit.is_empty() {
            return Err(Error::msg(format!("'{text}' is not a size: the unit is missing (for example 100MB)")));
        }
        if unit == "b" {
            return Err(Error::msg(format!("'{text}' is a size in bits, which is not supported; use B for bytes")));
        }
        let upper = unit.to_ascii_uppercase();
        let factor = DECIMAL
            .iter()
            .chain(BINARY.iter())
            .find(|(name, _)| *name == upper)
            .map(|(_, factor)| *factor)
            .ok_or_else(|| Error::msg(format!("'{text}' is not a size: unknown unit '{unit}'")))?;
        // Scripts are written on machines with either decimal separator.
        let value: f64 =
            number.replace(',', ".").parse().map_err(|_| Error::msg(format!("'{text}' is not a size: '{number}' is not a number")))?;
        let bytes = value * factor as f64;
        if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
            return Err(Error::msg(format!("'{text}' is out of range for a size")));
        }
        Ok(ByteSize(bytes.round() as u64))
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (unit, factor) = DECIMAL.iter().find(|(_, factor)| self.0 >= *factor).copied().unwrap_or(("B", 1));
        let value = self.0 as f64 / factor as f64;
        let mut text = format!("{value:.2}");
        if text.contains('.') {
            text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
        }
        write!(f, "{text} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> u64 {
        text.parse::<ByteSize>().unwrap().0
    }

    #[test]
    fn decimal_units_match_the_reference_library() {
        // Values checked against ByteSize 2.0.0: ByteSize.Parse("100MB").Bytes etc.
        assert_eq!(parse("100MB"), 100_000_000);
        assert_eq!(parse("16MB"), 16_000_000);
        assert_eq!(parse("16GB"), 16_000_000_000);
        assert_eq!(parse("1KB"), 1_000);
        assert_eq!(parse("100 MB"), 100_000_000);
        assert_eq!(parse("16gb"), 16_000_000_000);
    }

    #[test]
    fn binary_units() {
        assert_eq!(parse("1KiB"), 1024);
        assert_eq!(parse("1MiB"), 1 << 20);
        assert_eq!(parse("2GiB"), 2 << 30);
    }

    #[test]
    fn either_decimal_separator() {
        assert_eq!(parse("1.5GB"), 1_500_000_000);
        assert_eq!(parse("1,5GB"), 1_500_000_000);
    }

    #[test]
    fn rejects_what_is_not_a_size() {
        for bad in ["", "*", "GB", "12", "12 parsecs", "8b"] {
            assert!(bad.parse::<ByteSize>().is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn display_uses_the_largest_decimal_unit() {
        assert_eq!(ByteSize(100_000_000).to_string(), "100 MB");
        assert_eq!(ByteSize(16_000_000_000).to_string(), "16 GB");
        assert_eq!(ByteSize(1_500_000_000).to_string(), "1.5 GB");
        assert_eq!(ByteSize(1024).to_string(), "1.02 KB");
        assert_eq!(ByteSize(0).to_string(), "0 B");
        assert_eq!(ByteSize(999).to_string(), "999 B");
    }
}
