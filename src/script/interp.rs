//! Executes a parsed script.
//!
//! The interpreter knows nothing about disks or downloads: every function a
//! script calls is delegated to a [`Host`].

use std::collections::BTreeMap;

use crate::error::{Error, Pos, Result};
use crate::script::ast::{Call, Expr, Part, Script, Stmt, Template};
use crate::script::value::Value;

/// What the interpreter needs from its surroundings.
pub trait Host {
    /// Whether `name` is a function the host can run.
    fn has_function(&self, name: &str) -> bool;
    /// Run a function. Errors abort the script.
    fn call(&mut self, name: &str, args: Vec<Value>, pos: Pos) -> Result<Value>;
    /// Show a `'message'` statement to the user.
    fn echo(&mut self, text: &str);
}

pub type Variables = BTreeMap<String, Value>;

/// Scripts recurse only by mistake; stop long before the native stack does.
const MAX_CALL_DEPTH: usize = 64;

/// Run the `Main` procedure of `script`. All variables are global, as in the
/// original language, and the final set is returned.
pub fn run(script: &Script, variables: Variables, host: &mut dyn Host) -> Result<Variables> {
    let main = script.procedure("Main").ok_or_else(|| Error::msg("the script has no 'Main' procedure"))?;
    let mut interpreter = Interpreter { script, variables, host, depth: 0 };
    interpreter.block(&main.body)?;
    Ok(interpreter.variables)
}

struct Interpreter<'a> {
    script: &'a Script,
    variables: Variables,
    host: &'a mut dyn Host,
    depth: usize,
}

impl Interpreter<'_> {
    fn block(&mut self, statements: &[Stmt]) -> Result<()> {
        statements.iter().try_for_each(|statement| self.statement(statement))
    }

    fn statement(&mut self, statement: &Stmt) -> Result<()> {
        match statement {
            Stmt::Echo { text, .. } => self.host.echo(text),
            Stmt::Assign { name, expr, .. } => {
                let value = self.eval(expr)?;
                self.variables.insert(name.clone(), value);
            }
            Stmt::Call(call) => {
                self.call(call)?;
            }
            Stmt::If { cond, then, otherwise, .. } => {
                let met = self.eval(cond)?.to_bool().map_err(|e| e.at(cond.pos()))?;
                if met {
                    self.block(then)?;
                } else if let Some(otherwise) = otherwise {
                    self.block(otherwise)?;
                }
            }
        }
        Ok(())
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value> {
        match expr {
            Expr::Int(value, _) => Ok(Value::Int(*value)),
            Expr::Double(value, _) => Ok(Value::Double(*value)),
            Expr::Bool(value, _) => Ok(Value::Bool(*value)),
            Expr::Str(template, pos) => self.interpolate(template, *pos).map(Value::Str),
            Expr::Var(name, pos) => self.variables.get(name).cloned().ok_or_else(|| unset(name, *pos)),
            Expr::Call(call) => self.call(call),
            Expr::Not(inner, pos) => self.eval(inner)?.not().map_err(|e| e.at(*pos)),
            Expr::Binary { op, left, right, pos } => {
                // Both sides are always evaluated, as in the original language.
                let left = self.eval(left)?;
                let right = self.eval(right)?;
                Value::binary(*op, &left, &right).map_err(|e| e.at(*pos))
            }
        }
    }

    fn interpolate(&self, template: &Template, pos: Pos) -> Result<String> {
        let mut text = String::new();
        for part in &template.parts {
            match part {
                Part::Text(literal) => text.push_str(literal),
                Part::Var(name) => {
                    let value = self.variables.get(name).ok_or_else(|| unset(name, pos))?;
                    text.push_str(&value.to_string());
                }
            }
        }
        Ok(text)
    }

    fn call(&mut self, call: &Call) -> Result<Value> {
        if let Some(procedure) = self.script.procedure(&call.name) {
            if !call.args.is_empty() {
                return Err(Error::script(call.pos, format!("procedure '{}' does not take arguments", call.name)));
            }
            if self.depth >= MAX_CALL_DEPTH {
                return Err(Error::script(call.pos, format!("procedure '{}' calls itself without end", call.name)));
            }
            self.depth += 1;
            let result = self.block(&procedure.body);
            self.depth -= 1;
            return result.map(|()| Value::Unit);
        }
        if !self.host.has_function(&call.name) {
            return Err(Error::script(call.pos, format!("'{}' is not a known function or procedure", call.name)));
        }
        let args = call.args.iter().map(|arg| self.eval(arg)).collect::<Result<Vec<_>>>()?;
        self.host.call(&call.name, args, call.pos).map_err(|e| e.at(call.pos))
    }
}

fn unset(name: &str, pos: Pos) -> Error {
    Error::script(pos, format!("'{name}' is used before it has a value"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::parser::parse;
    use crate::size::ByteSize;

    /// Records what the script did.
    #[derive(Default)]
    struct Recorder {
        log: Vec<String>,
    }

    impl Host for Recorder {
        fn has_function(&self, name: &str) -> bool {
            matches!(name, "Log" | "Join" | "Free" | "Size" | "Boom")
        }

        fn call(&mut self, name: &str, args: Vec<Value>, _pos: Pos) -> Result<Value> {
            let text = args.iter().map(Value::to_string).collect::<Vec<_>>();
            match name {
                "Log" => {
                    self.log.push(text.join("|"));
                    Ok(Value::Unit)
                }
                "Join" => Ok(Value::Str(text.join("+"))),
                "Free" => Ok(Value::Size(ByteSize::from_gb(4))),
                "Size" => args[0].to_size().map(Value::Size),
                _ => Err(Error::msg("boom")),
            }
        }

        fn echo(&mut self, text: &str) {
            self.log.push(format!("echo:{text}"));
        }
    }

    fn run_script(source: &str, vars: &[(&str, Value)]) -> (Result<Variables>, Vec<String>) {
        let script = parse(source).unwrap();
        let variables = vars.iter().map(|(name, value)| (name.to_string(), value.clone())).collect();
        let mut host = Recorder::default();
        let result = run(&script, variables, &mut host);
        (result, host.log)
    }

    #[test]
    fn procedures_share_one_set_of_variables() {
        let (result, log) = run_script(
            "Main { Common(); 'Working' Log(\"{packages}\\Drivers\", Disk); }\n\
             Common { packages = \"Packages\"; }",
            &[("Disk", Value::Int(3))],
        );
        assert_eq!(log, ["echo:Working", "Packages\\Drivers|3"]);
        assert_eq!(result.unwrap()["packages"], Value::Str("Packages".into()));
    }

    #[test]
    fn if_else_follows_the_condition() {
        let source = "Main { if (Free() < Size(\"{Need}GB\")) { Log(\"shrink\"); } else { Log(\"enough\"); } }";
        assert_eq!(run_script(source, &[("Need", Value::Double(16.0))]).1, ["shrink"]);
        assert_eq!(run_script(source, &[("Need", Value::Double(2.0))]).1, ["enough"]);
    }

    #[test]
    fn nested_calls_and_escapes() {
        let (_, log) = run_script("Main { guid = \"7619\"; Log(Join(\"a\", 1), \"/set {{{guid}}} x\", \"/d \"\"Menu\"\"\"); }", &[]);
        assert_eq!(log, ["a+1|/set {7619} x|/d \"Menu\""]);
    }

    #[test]
    fn errors_carry_the_position_of_the_failing_call() {
        let (result, log) = run_script("Main\n{\n\tLog(\"before\");\n\tBoom();\n\tLog(\"after\");\n}", &[]);
        let err = result.unwrap_err();
        assert_eq!(err.pos(), Some(Pos::new(4, 2)));
        assert!(err.to_string().contains("boom"));
        assert_eq!(log, ["before"]);
    }

    #[test]
    fn missing_things_are_reported() {
        let message = |source| run_script(source, &[]).0.unwrap_err().to_string();
        assert!(message("Other { }").contains("no 'Main'"));
        assert!(message("Main { Log(missing); }").contains("'missing' is used before it has a value"));
        assert!(message("Main { Log(\"{missing}\"); }").contains("'missing'"));
        assert!(message("Main { Nope(); }").contains("'Nope' is not a known function"));
        assert!(message("Main { if (1) { } }").contains("expected a boolean"));
        assert!(message("Main { Main(); }").contains("without end"));
        assert!(message("Main { Sub(1); } Sub { }").contains("does not take arguments"));
    }
}
