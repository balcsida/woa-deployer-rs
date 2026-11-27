//! `// Requires ...` declarations: the inputs a script needs from the user.
//!
//! ```text
//! // Requires WimFile "WimFile" As "Choose the .wim file you want to deploy"
//! // Requires Disk "Disk" As "Select the disk of your phone"
//! // Requires Double:14:16:25 "DeploymentSize" As "Size (GB) to allocate"
//! ```
//!
//! They are comments to the parser, so they are read from the raw text.

use std::path::Path;

use crate::error::{Error, Result};
use crate::script::interp::Variables;
use crate::script::value::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A disk number. Sets the variable `<key>`.
    Disk,
    /// A Windows image. Sets `<key>Path` and `<key>Index`.
    WimFile,
    /// A number within a range. Sets `<key>`.
    Double { min: f64, default: f64, max: f64 },
    /// A whole number within a range. Sets `<key>`.
    Int { min: i64, default: i64, max: i64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    pub key: String,
    pub kind: Kind,
    pub description: String,
    pub line: u32,
}

impl Requirement {
    /// Names of the script variables this requirement provides.
    pub fn variables(&self) -> Vec<String> {
        match self.kind {
            Kind::WimFile => vec![format!("{}Path", self.key), format!("{}Index", self.key)],
            _ => vec![self.key.clone()],
        }
    }

    /// How to supply it on the command line.
    pub fn usage(&self) -> String {
        match &self.kind {
            Kind::Disk => format!("--set {}=<disk number>", self.key),
            Kind::WimFile => format!("--set {0}=<path to .wim> [--set {0}Index=<n>]", self.key),
            Kind::Double { min, default, max } => {
                format!("--set {}=<{min} to {max}, default {default}>", self.key)
            }
            Kind::Int { min, default, max } => format!("--set {}=<{min} to {max}, default {default}>", self.key),
        }
    }
}

/// Find every requirement declared in `source`.
pub fn parse(source: &str) -> Result<Vec<Requirement>> {
    let mut found: Vec<Requirement> = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let line_number = index as u32 + 1;
        let Some(rest) = line.trim_start_matches('\u{feff}').trim_start().strip_prefix("//") else { continue };
        let mut words = rest.split_whitespace();
        if !words.next().is_some_and(|word| word.eq_ignore_ascii_case("requires")) {
            continue;
        }
        let bad = |why: &str| {
            Error::msg(format!(
                "line {line_number}: malformed requirement ({why}); expected: // Requires <Type> \"<Name>\" As \"<Description>\""
            ))
        };
        let kind_text = words.next().ok_or_else(|| bad("the type is missing"))?;
        let after_kind = &rest[rest.find(kind_text).unwrap_or(0) + kind_text.len()..];
        let (key, after_key) = quoted(after_kind).ok_or_else(|| bad("the quoted name is missing"))?;
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(bad("the name must be a single word"));
        }
        let tail = after_key.trim_start();
        let after_as = match tail.get(..2) {
            Some(word) if word.eq_ignore_ascii_case("as") => &tail[2..],
            _ => return Err(bad("'As' is missing")),
        };
        let (description, _) = quoted(after_as).ok_or_else(|| bad("the quoted description is missing"))?;
        let kind = parse_kind(kind_text).map_err(|why| bad(&why))?;
        if found.iter().any(|existing| existing.key == key) {
            return Err(bad(&format!("'{key}' is declared twice")));
        }
        found.push(Requirement { key: key.to_string(), kind, description: description.to_string(), line: line_number });
    }
    Ok(found)
}

/// The text between the first pair of double quotes, and what follows it.
fn quoted(text: &str) -> Option<(&str, &str)> {
    let start = text.find('"')? + 1;
    let length = text[start..].find('"')?;
    if !text[..start - 1].trim().is_empty() {
        return None;
    }
    Some((&text[start..start + length], &text[start + length + 1..]))
}

fn parse_kind(text: &str) -> std::result::Result<Kind, String> {
    let mut fields = text.split(':');
    let name = fields.next().unwrap_or_default().to_ascii_lowercase();
    let range: Vec<&str> = fields.collect();
    let three = |what: &str| -> std::result::Result<[&str; 3], String> {
        <[&str; 3]>::try_from(range.clone()).map_err(|_| format!("{what} needs min, default and max, as in {what}:14:16:25"))
    };
    match name.as_str() {
        "disk" if range.is_empty() => Ok(Kind::Disk),
        "wimfile" if range.is_empty() => Ok(Kind::WimFile),
        "double" | "doublenumber" => {
            let [min, default, max] = three("Double")?.map(|field| field.parse::<f64>());
            match (min, default, max) {
                (Ok(min), Ok(default), Ok(max)) if min <= default && default <= max => Ok(Kind::Double { min, default, max }),
                _ => Err("the range must be numbers with min <= default <= max".into()),
            }
        }
        "int" | "integer" => {
            let [min, default, max] = three("Int")?.map(|field| field.parse::<i64>());
            match (min, default, max) {
                (Ok(min), Ok(default), Ok(max)) if min <= default && default <= max => Ok(Kind::Int { min, default, max }),
                _ => Err("the range must be whole numbers with min <= default <= max".into()),
            }
        }
        _ => Err(format!("unknown type '{text}'")),
    }
}

/// Turn `name=value` settings from the user into script variables, checking
/// them against the declared requirements. Settings that match no requirement
/// are passed through as strings so ad-hoc scripts can still be parameterised.
pub fn resolve(requirements: &[Requirement], settings: &[(String, String)]) -> Result<(Variables, Vec<String>)> {
    let mut variables = Variables::new();
    let mut notes = Vec::new();
    let mut missing = Vec::new();
    let lookup = |name: &str| settings.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let mut consumed: Vec<String> = Vec::new();

    for requirement in requirements {
        let key = &requirement.key;
        match &requirement.kind {
            Kind::Disk => match lookup(key) {
                Some(text) => {
                    let number: u32 = text.trim().parse().map_err(|_| Error::msg(format!("{key} must be a disk number, not '{text}'")))?;
                    variables.insert(key.clone(), Value::Int(number.into()));
                    consumed.push(key.clone());
                }
                None => missing.push(requirement),
            },
            Kind::WimFile => {
                let (path_key, index_key) = (format!("{key}Path"), format!("{key}Index"));
                match lookup(key).or_else(|| lookup(&path_key)) {
                    Some(path) => {
                        let index = match lookup(&index_key) {
                            Some(text) => text
                                .trim()
                                .parse::<u32>()
                                .ok()
                                .filter(|index| *index >= 1)
                                .ok_or_else(|| Error::msg(format!("{index_key} must be 1 or more, not '{text}'")))?,
                            None => {
                                notes.push(format!("{index_key} not set; using image index 1"));
                                1
                            }
                        };
                        variables.insert(path_key.clone(), Value::Str(absolute(path)));
                        variables.insert(index_key.clone(), Value::Int(index.into()));
                        consumed.extend([key.clone(), path_key, index_key]);
                    }
                    None => missing.push(requirement),
                }
            }
            Kind::Double { min, default, max } => {
                let value = match lookup(key) {
                    Some(text) => text
                        .trim()
                        .replace(',', ".")
                        .parse::<f64>()
                        .map_err(|_| Error::msg(format!("{key} must be a number, not '{text}'")))?,
                    None => {
                        notes.push(format!("{key} not set; using the default {default}"));
                        *default
                    }
                };
                if !(*min..=*max).contains(&value) {
                    return Err(Error::msg(format!("{key} must be between {min} and {max}, not {value}")));
                }
                variables.insert(key.clone(), Value::Double(value));
                consumed.push(key.clone());
            }
            Kind::Int { min, default, max } => {
                let value = match lookup(key) {
                    Some(text) => {
                        text.trim().parse::<i64>().map_err(|_| Error::msg(format!("{key} must be a whole number, not '{text}'")))?
                    }
                    None => {
                        notes.push(format!("{key} not set; using the default {default}"));
                        *default
                    }
                };
                if !(*min..=*max).contains(&value) {
                    return Err(Error::msg(format!("{key} must be between {min} and {max}, not {value}")));
                }
                variables.insert(key.clone(), Value::Int(value));
                consumed.push(key.clone());
            }
        }
    }

    if !missing.is_empty() {
        let mut message = String::from("the script needs values it was not given:");
        for requirement in missing {
            message.push_str(&format!("\n  {}\n      {}", requirement.usage(), requirement.description));
        }
        return Err(Error::msg(message));
    }

    for (key, value) in settings {
        if !consumed.contains(key) {
            variables.insert(key.clone(), Value::Str(value.clone()));
        }
    }
    Ok((variables, notes))
}

/// Scripts run with paths relative to their own folder, so a path typed by
/// the user has to be pinned to where the user typed it.
fn absolute(path: &str) -> String {
    std::path::absolute(Path::new(path)).map(|p| p.display().to_string()).unwrap_or_else(|_| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "// Requires WimFile \"WimFile\" As \"Choose the .wim (or .esd) file\"\n\
        // Requires Disk \"Disk\" As \"Select the disk, please\"\n\
        // Requires Double:14:16:25 \"DeploymentSize\" As \"Size (GB)\"\n\
        // an ordinary comment\n\
        Main { }\n";

    fn settings(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn declarations_are_found_with_their_details() {
        let requirements = parse(HEADER).unwrap();
        assert_eq!(requirements.len(), 3);
        assert_eq!(requirements[0].kind, Kind::WimFile);
        assert_eq!(requirements[0].description, "Choose the .wim (or .esd) file");
        assert_eq!(
            requirements[1],
            Requirement { key: "Disk".into(), kind: Kind::Disk, description: "Select the disk, please".into(), line: 2 }
        );
        assert_eq!(requirements[2].kind, Kind::Double { min: 14.0, default: 16.0, max: 25.0 });
        assert_eq!(requirements[0].variables(), ["WimFilePath", "WimFileIndex"]);
    }

    #[test]
    fn values_become_typed_variables() {
        let requirements = parse(HEADER).unwrap();
        let given = settings(&[("WimFile", r"C:\images\install.wim"), ("Disk", "3"), ("WimFileIndex", "2")]);
        let (variables, notes) = resolve(&requirements, &given).unwrap();
        assert_eq!(variables["Disk"], Value::Int(3));
        assert_eq!(variables["WimFilePath"], Value::Str(r"C:\images\install.wim".into()));
        assert_eq!(variables["WimFileIndex"], Value::Int(2));
        assert_eq!(variables["DeploymentSize"], Value::Double(16.0));
        assert_eq!(notes, ["DeploymentSize not set; using the default 16"]);
    }

    #[test]
    fn missing_and_invalid_values_are_explained() {
        let requirements = parse(HEADER).unwrap();
        let message = resolve(&requirements, &settings(&[("Disk", "3")])).unwrap_err().to_string();
        assert!(message.contains("--set WimFile=<path to .wim>"), "{message}");
        assert!(message.contains("Choose the .wim (or .esd) file"), "{message}");
        assert!(!message.contains("--set Disk"), "{message}");

        let all = |extra: (&str, &str)| settings(&[("WimFile", "x.wim"), ("Disk", "3"), extra]);
        assert!(resolve(&requirements, &all(("DeploymentSize", "40"))).unwrap_err().to_string().contains("between 14 and 25"));
        assert!(resolve(&requirements, &all(("Disk", "C:"))).unwrap_err().to_string().contains("disk number"));
        assert!(resolve(&requirements, &all(("WimFileIndex", "0"))).unwrap_err().to_string().contains("1 or more"));
    }

    #[test]
    fn extra_settings_pass_through_as_strings() {
        let (variables, _) = resolve(&[], &settings(&[("downloadFolder", "Feed")])).unwrap();
        assert_eq!(variables["downloadFolder"], Value::Str("Feed".into()));
    }

    #[test]
    fn malformed_declarations_are_rejected() {
        for bad in [
            "// Requires Disk Disk As \"x\"",
            "// Requires Disk \"Disk\" \"x\"",
            "// Requires Floppy \"A\" As \"x\"",
            "// Requires Double:1:2 \"N\" As \"x\"",
            "// Requires Double:5:2:9 \"N\" As \"x\"",
            "// Requires Disk \"D\" As \"x\"\n// Requires Disk \"D\" As \"y\"",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
        // Case and spacing are forgiving, as in the original.
        assert_eq!(parse("  //requires   disk \"D\"  as  \"x\"").unwrap().len(), 1);
    }
}
