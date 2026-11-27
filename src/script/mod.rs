//! The deployment script language: loading, parsing, checking and running.

pub mod ast;
pub mod check;
pub mod interp;
pub mod lexer;
pub mod parser;
pub mod requirements;
pub mod value;

use std::path::{Path, PathBuf};

use crate::error::{Error, Pos, Result};

/// Script text after `#include` lines have been expanded, remembering which
/// file and line every line came from so errors can point at the right place.
#[derive(Debug, Clone)]
pub struct Source {
    pub text: String,
    files: Vec<PathBuf>,
    /// For each line of `text`: index into `files` and the line number there.
    origins: Vec<(usize, u32)>,
}

const MAX_INCLUDE_DEPTH: usize = 16;

impl Source {
    /// Source that does not come from a file (no `#include` support).
    pub fn from_text(name: &str, text: &str) -> Source {
        let origins = (1..=text.lines().count().max(1) as u32).map(|line| (0, line)).collect();
        Source { text: text.to_string(), files: vec![PathBuf::from(name)], origins }
    }

    /// Read a script, expanding `#include <path>` lines. Included paths are
    /// relative to the file that includes them.
    pub fn load(path: &Path) -> Result<Source> {
        let mut source = Source { text: String::new(), files: Vec::new(), origins: Vec::new() };
        source.append(path, 0)?;
        Ok(source)
    }

    fn append(&mut self, path: &Path, depth: usize) -> Result<()> {
        if depth > MAX_INCLUDE_DEPTH {
            return Err(Error::msg(format!("{}: #include is nested too deeply (is it including itself?)", path.display())));
        }
        let bytes = std::fs::read(path).map_err(|e| Error::io(format!("cannot read {}", path.display()), e))?;
        let text = String::from_utf8_lossy(&bytes);
        let file = self.files.len();
        self.files.push(path.to_path_buf());
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim_start_matches('\u{feff}').trim();
            if let Some(target) = trimmed.strip_prefix("#include").filter(|rest| rest.starts_with(char::is_whitespace)) {
                let target = target.trim().trim_matches('"');
                let included = path.parent().unwrap_or(Path::new(".")).join(target);
                self.append(&included, depth + 1).map_err(|e| Error::msg(format!("{}:{}: {}", path.display(), index + 1, e.message())))?;
            } else {
                self.text.push_str(line);
                self.text.push('\n');
                self.origins.push((file, index as u32 + 1));
            }
        }
        Ok(())
    }

    /// The file the script was loaded from.
    pub fn path(&self) -> &Path {
        &self.files[0]
    }

    /// `file:line:column` for a position in the expanded text.
    pub fn locate(&self, pos: Pos) -> String {
        match self.origins.get(pos.line.saturating_sub(1) as usize) {
            Some((file, line)) => format!("{}:{}:{}", self.files[*file].display(), line, pos.col),
            None => format!("{}:{}:{}", self.files[0].display(), pos.line, pos.col),
        }
    }

    /// An error message prefixed with where in the script it happened.
    pub fn describe(&self, error: &Error) -> String {
        match error.pos() {
            Some(pos) => format!("{}: {}", self.locate(pos), error.message()),
            None => format!("{}: {}", self.path().display(), error.message()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_are_expanded_and_positions_map_back() {
        let dir = std::env::temp_dir().join(format!("woa-deployer-include-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shared")).unwrap();
        std::fs::write(dir.join("Main.txt"), "\u{feff}Main\n{\n\tCommon();\n}\n#include shared/Common.txt\n").unwrap();
        std::fs::write(dir.join("shared/Common.txt"), "Common\n{\n\tx = ;\n}\n").unwrap();

        let source = Source::load(&dir.join("Main.txt")).unwrap();
        let error = parser::parse(&source.text).unwrap_err();
        let described = source.describe(&error);
        std::fs::remove_dir_all(&dir).unwrap();

        // Line 7 of the expanded text is line 3 of the included file.
        assert_eq!(error.pos().map(|p| p.line), Some(7));
        assert!(described.contains("Common.txt:3:6"), "{described}");
    }

    #[test]
    fn a_missing_include_names_the_including_line() {
        let dir = std::env::temp_dir().join(format!("woa-deployer-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Main.txt"), "Main { }\n#include nowhere.txt\n").unwrap();
        let message = Source::load(&dir.join("Main.txt")).unwrap_err().to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(message.contains("Main.txt:2:") && message.contains("nowhere.txt"), "{message}");
    }
}
