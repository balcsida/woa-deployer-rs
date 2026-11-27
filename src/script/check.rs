//! Static checks: problems that can be found without running a script.

use std::collections::BTreeSet;

use crate::error::Pos;
use crate::script::ast::{Call, Expr, Script, Stmt};
use crate::script::requirements::Requirement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub pos: Pos,
    pub message: String,
}

/// Number of arguments a function accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arity {
    pub min: usize,
    pub max: usize,
}

/// The functions a script may call.
pub trait Catalog {
    fn arity(&self, name: &str) -> Option<Arity>;
}

/// `given` names variables that are supplied from outside the script, in
/// addition to the ones its requirements provide.
pub fn check(script: &Script, requirements: &[Requirement], given: &[String], catalog: &dyn Catalog) -> Vec<Diagnostic> {
    let mut checker = Checker { script, catalog, diagnostics: Vec::new(), defined: BTreeSet::new(), called: BTreeSet::new() };

    for requirement in requirements {
        checker.defined.extend(requirement.variables());
    }
    checker.defined.extend(given.iter().cloned());
    for procedure in &script.procedures {
        collect_assignments(&procedure.body, &mut checker.defined);
    }

    if script.procedure("Main").is_none() {
        checker.error(Pos::new(1, 1), "the script has no 'Main' procedure".into());
    }
    let mut seen = BTreeSet::new();
    for procedure in &script.procedures {
        if !seen.insert(procedure.name.as_str()) {
            checker.error(procedure.pos, format!("procedure '{}' is defined more than once", procedure.name));
        }
        if catalog.arity(&procedure.name).is_some() {
            checker.warning(procedure.pos, format!("procedure '{0}' hides the built-in function '{0}'", procedure.name));
        }
        checker.block(&procedure.body);
    }
    for procedure in &script.procedures {
        if procedure.name != "Main" && !checker.called.contains(procedure.name.as_str()) {
            checker.warning(procedure.pos, format!("procedure '{}' is never called", procedure.name));
        }
    }

    let mut diagnostics = checker.diagnostics;
    diagnostics.sort_by_key(|d| (d.pos.line, d.pos.col));
    diagnostics
}

fn collect_assignments(statements: &[Stmt], defined: &mut BTreeSet<String>) {
    for statement in statements {
        match statement {
            Stmt::Assign { name, .. } => {
                defined.insert(name.clone());
            }
            Stmt::If { then, otherwise, .. } => {
                collect_assignments(then, defined);
                if let Some(otherwise) = otherwise {
                    collect_assignments(otherwise, defined);
                }
            }
            Stmt::Call(_) | Stmt::Echo { .. } => {}
        }
    }
}

struct Checker<'a> {
    script: &'a Script,
    catalog: &'a dyn Catalog,
    diagnostics: Vec<Diagnostic>,
    /// Variables that receive a value somewhere: from a requirement or an assignment.
    defined: BTreeSet<String>,
    called: BTreeSet<&'a str>,
}

impl<'a> Checker<'a> {
    fn error(&mut self, pos: Pos, message: String) {
        self.diagnostics.push(Diagnostic { severity: Severity::Error, pos, message });
    }

    fn warning(&mut self, pos: Pos, message: String) {
        self.diagnostics.push(Diagnostic { severity: Severity::Warning, pos, message });
    }

    fn block(&mut self, statements: &'a [Stmt]) {
        for statement in statements {
            match statement {
                Stmt::Echo { .. } => {}
                Stmt::Assign { expr, .. } => self.expr(expr),
                Stmt::Call(call) => self.call(call),
                Stmt::If { cond, then, otherwise, .. } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(otherwise) = otherwise {
                        self.block(otherwise);
                    }
                }
            }
        }
    }

    fn expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Int(..) | Expr::Double(..) | Expr::Bool(..) => {}
            Expr::Str(template, pos) => {
                for name in template.variables() {
                    self.reference(name, *pos);
                }
            }
            Expr::Var(name, pos) => self.reference(name, *pos),
            Expr::Call(call) => self.call(call),
            Expr::Not(inner, _) => self.expr(inner),
            Expr::Binary { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
        }
    }

    fn reference(&mut self, name: &str, pos: Pos) {
        if !self.defined.contains(name) {
            self.error(pos, format!("'{name}' is never given a value"));
        }
    }

    fn call(&mut self, call: &'a Call) {
        for arg in &call.args {
            self.expr(arg);
        }
        if let Some(procedure) = self.script.procedure(&call.name) {
            self.called.insert(procedure.name.as_str());
            if !call.args.is_empty() {
                self.error(call.pos, format!("procedure '{}' does not take arguments", call.name));
            }
            return;
        }
        match self.catalog.arity(&call.name) {
            None => self.error(call.pos, format!("'{}' is not a known function or procedure", call.name)),
            Some(Arity { min, max }) if call.args.len() < min || call.args.len() > max => {
                let expected = if min == max { format!("{min}") } else { format!("{min} to {max}") };
                self.error(call.pos, format!("'{}' takes {expected} argument(s) but is given {}", call.name, call.args.len()));
            }
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{parser, requirements};

    struct Fixed;
    impl Catalog for Fixed {
        fn arity(&self, name: &str) -> Option<Arity> {
            match name {
                "Unzip" => Some(Arity { min: 2, max: 3 }),
                "Fail" => Some(Arity { min: 1, max: 1 }),
                "Copy" => Some(Arity { min: 2, max: 2 }),
                _ => None,
            }
        }
    }

    fn messages(source: &str) -> Vec<String> {
        let script = parser::parse(source).unwrap();
        let requirements = requirements::parse(source).unwrap();
        check(&script, &requirements, &["Preset".to_string()], &Fixed)
            .into_iter()
            .map(|d| format!("{:?} {}:{} {}", d.severity, d.pos.line, d.pos.col, d.message))
            .collect()
    }

    #[test]
    fn a_sound_script_has_no_diagnostics() {
        let source = "// Requires Disk \"Disk\" As \"x\"\n\
            // Requires WimFile \"WimFile\" As \"x\"\n\
            Main { Prepare(); Unzip(WimFilePath, \"{packages}\\{Disk}\"); }\n\
            Prepare { packages = \"Packages\"; if (true) { other = WimFileIndex; } Fail(Preset); }";
        assert_eq!(messages(source), Vec::<String>::new());
    }

    #[test]
    fn problems_are_reported_in_source_order() {
        let source =
            "Main\n{\n\tUnzip(\"a\");\n\tNope(1);\n\tFail(\"{ghost}\");\n\tHelper(1);\n}\nHelper { }\nUnused { }\nHelper { }\nCopy { }";
        assert_eq!(
            messages(source),
            [
                "Error 3:2 'Unzip' takes 2 to 3 argument(s) but is given 1",
                "Error 4:2 'Nope' is not a known function or procedure",
                "Error 5:7 'ghost' is never given a value",
                "Error 6:2 procedure 'Helper' does not take arguments",
                "Warning 9:1 procedure 'Unused' is never called",
                "Error 10:1 procedure 'Helper' is defined more than once",
                "Warning 11:1 procedure 'Copy' hides the built-in function 'Copy'",
                "Warning 11:1 procedure 'Copy' is never called",
            ]
        );
    }

    #[test]
    fn missing_main_is_an_error() {
        assert_eq!(
            messages("Other { }"),
            ["Error 1:1 the script has no 'Main' procedure", "Warning 1:1 procedure 'Other' is never called"]
        );
    }
}
