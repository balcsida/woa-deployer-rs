//! Syntax tree of a deployment script.

use crate::error::Pos;
use crate::script::value::BinaryOp;

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub procedures: Vec<Procedure>,
}

impl Script {
    pub fn procedure(&self, name: &str) -> Option<&Procedure> {
        self.procedures.iter().find(|p| p.name == name)
    }

    /// Every name the script calls, procedures and functions alike.
    pub fn called_names(&self) -> std::collections::BTreeSet<&str> {
        fn in_expr<'a>(expr: &'a Expr, names: &mut std::collections::BTreeSet<&'a str>) {
            match expr {
                Expr::Call(call) => in_call(call, names),
                Expr::Not(inner, _) => in_expr(inner, names),
                Expr::Binary { left, right, .. } => {
                    in_expr(left, names);
                    in_expr(right, names);
                }
                Expr::Str(..) | Expr::Int(..) | Expr::Double(..) | Expr::Bool(..) | Expr::Var(..) => {}
            }
        }
        fn in_call<'a>(call: &'a Call, names: &mut std::collections::BTreeSet<&'a str>) {
            names.insert(&call.name);
            call.args.iter().for_each(|arg| in_expr(arg, names));
        }
        fn in_block<'a>(statements: &'a [Stmt], names: &mut std::collections::BTreeSet<&'a str>) {
            for statement in statements {
                match statement {
                    Stmt::Echo { .. } => {}
                    Stmt::Assign { expr, .. } => in_expr(expr, names),
                    Stmt::Call(call) => in_call(call, names),
                    Stmt::If { cond, then, otherwise, .. } => {
                        in_expr(cond, names);
                        in_block(then, names);
                        in_block(otherwise.as_deref().unwrap_or_default(), names);
                    }
                }
            }
        }
        let mut names = std::collections::BTreeSet::new();
        self.procedures.iter().for_each(|procedure| in_block(&procedure.body, &mut names));
        names
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Procedure {
    pub name: String,
    pub pos: Pos,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `name = expr;`
    Assign { name: String, pos: Pos, expr: Expr },
    /// `Name(args);` where the name is a procedure or a function.
    Call(Call),
    /// `'message'`: shown to the user as is.
    Echo { text: String, pos: Pos },
    /// `if (cond) { ... } else { ... }`
    If { cond: Expr, then: Vec<Stmt>, otherwise: Option<Vec<Stmt>>, pos: Pos },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub args: Vec<Expr>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Str(Template, Pos),
    Int(i64, Pos),
    Double(f64, Pos),
    Bool(bool, Pos),
    Var(String, Pos),
    Call(Call),
    Not(Box<Expr>, Pos),
    Binary { op: BinaryOp, left: Box<Expr>, right: Box<Expr>, pos: Pos },
}

impl Expr {
    pub fn pos(&self) -> Pos {
        match self {
            Expr::Str(_, pos)
            | Expr::Int(_, pos)
            | Expr::Double(_, pos)
            | Expr::Bool(_, pos)
            | Expr::Var(_, pos)
            | Expr::Not(_, pos)
            | Expr::Binary { pos, .. } => *pos,
            Expr::Call(call) => call.pos,
        }
    }
}

/// A string literal split into literal text and `{variable}` references.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Template {
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Var(String),
}

impl Template {
    /// Parse the raw text between the quotes of a string literal.
    ///
    /// * `""` is a literal quote, `{{` a literal `{`, `}}` a literal `}`.
    /// * `{name}` is replaced by the value of the variable `name`.
    ///
    /// A reference is only recognised when its braces are not themselves
    /// doubled, so `{{{guid}}}` yields `{`, the value of `guid`, then `}`.
    pub fn parse(raw: &str) -> Template {
        let chars: Vec<char> = raw.chars().collect();
        let mut parts = Vec::new();
        let mut text = String::new();
        let run = |from: usize, c: char| chars[from..].iter().take_while(|x| **x == c).count();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '"' if chars.get(i + 1) == Some(&'"') => {
                    text.push('"');
                    i += 2;
                }
                '{' => {
                    let open = run(i, '{');
                    text.extend(std::iter::repeat_n('{', open / 2));
                    i += open;
                    if open % 2 == 0 {
                        continue;
                    }
                    // One unpaired `{`: a reference if it closes before any other brace.
                    let name_len = chars[i..].iter().take_while(|c| **c != '{' && **c != '}').count();
                    let close = i + name_len;
                    let closing = if chars.get(close) == Some(&'}') { run(close, '}') } else { 0 };
                    if closing % 2 == 1 {
                        if !text.is_empty() {
                            parts.push(Part::Text(std::mem::take(&mut text)));
                        }
                        parts.push(Part::Var(chars[i..close].iter().collect()));
                        text.extend(std::iter::repeat_n('}', closing / 2));
                        i = close + closing;
                    } else {
                        text.push('{');
                    }
                }
                '}' => {
                    let close = run(i, '}');
                    text.extend(std::iter::repeat_n('}', close.div_ceil(2)));
                    i += close;
                }
                c => {
                    text.push(c);
                    i += 1;
                }
            }
        }
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Template { parts }
    }

    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Var(name) => Some(name.as_str()),
            Part::Text(_) => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Part {
        Part::Text(s.into())
    }
    fn var(s: &str) -> Part {
        Part::Var(s.into())
    }

    #[test]
    fn plain_text_and_references() {
        assert_eq!(Template::parse("plain").parts, [text("plain")]);
        assert_eq!(Template::parse("{packages}\\Changelog").parts, [var("packages"), text("\\Changelog")]);
        assert_eq!(Template::parse("Disk={Disk}, Name='EFIESP'").parts, [text("Disk="), var("Disk"), text(", Name='EFIESP'")]);
        assert_eq!(Template::parse("").parts, []);
    }

    #[test]
    fn doubled_braces_and_quotes_are_literals() {
        // The BCD lines of the Lumia scripts rely on all three of these.
        assert_eq!(Template::parse("/set {{{guid}}} path x").parts, [text("/set {"), var("guid"), text("} path x")]);
        assert_eq!(Template::parse("/set {{bootmgr}} displaybootmenu on").parts, [text("/set {bootmgr} displaybootmenu on")]);
        assert_eq!(Template::parse("/d \"\"Developer Menu\"\" /application").parts, [text("/d \"Developer Menu\" /application")]);
    }

    #[test]
    fn malformed_braces_stay_literal() {
        assert_eq!(Template::parse("{unclosed").parts, [text("{unclosed")]);
        assert_eq!(Template::parse("a } b").parts, [text("a } b")]);
        assert_eq!(Template::parse("{a{b}").parts, [text("{a"), var("b")]);
        assert_eq!(Template::parse("{x}}").parts, [text("{x}")]);
    }
}
