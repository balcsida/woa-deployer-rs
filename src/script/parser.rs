//! Recursive-descent parser for deployment scripts.
//!
//! ```text
//! script     := procedure*
//! procedure  := IDENT block
//! block      := '{' statement* '}'
//! statement  := ECHO
//!             | 'if' '(' expr ')' block ('else' block)?
//!             | IDENT '=' expr ';'
//!             | call ';'
//! call       := IDENT '(' (expr (',' expr)*)? ')'
//! expr       := and ('||' and)*
//! and        := compare ('&&' compare)*
//! compare    := sum (('<' | '<=' | '>' | '>=' | '==' | '!=') sum)*
//! sum        := product (('+' | '-') product)*
//! product    := unary (('*' | '/') unary)*
//! unary      := '!' factor | factor
//! factor     := '(' expr ')' | call | INT | DOUBLE | STRING | IDENT | 'true' | 'false'
//! ```

use crate::error::{Error, Pos, Result};
use crate::script::ast::{Call, Expr, Procedure, Script, Stmt, Template};
use crate::script::lexer::{Tok, Token, tokenize};
use crate::script::value::BinaryOp;

pub fn parse(source: &str) -> Result<Script> {
    let tokens = tokenize(source)?;
    let mut parser = Parser { tokens, i: 0 };
    let mut procedures = Vec::new();
    while parser.peek() != &Tok::Eof {
        procedures.push(parser.procedure()?);
    }
    Ok(Script { procedures })
}

struct Parser {
    tokens: Vec<Token>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.i].tok
    }

    fn peek_next(&self) -> &Tok {
        &self.tokens[(self.i + 1).min(self.tokens.len() - 1)].tok
    }

    fn pos(&self) -> Pos {
        self.tokens[self.i].pos
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.i].clone();
        if self.i + 1 < self.tokens.len() {
            self.i += 1;
        }
        token
    }

    fn unexpected(&self, expected: &str) -> Error {
        Error::syntax(self.pos(), format!("expected {expected} but found {}", self.peek().describe()))
    }

    fn expect(&mut self, tok: Tok, expected: &str) -> Result<Pos> {
        if *self.peek() == tok { Ok(self.advance().pos) } else { Err(self.unexpected(expected)) }
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        let found = self.peek() == tok;
        if found {
            self.advance();
        }
        found
    }

    fn procedure(&mut self) -> Result<Procedure> {
        let pos = self.pos();
        let Tok::Ident(name) = self.peek().clone() else {
            return Err(self.unexpected("a procedure name"));
        };
        self.advance();
        if *self.peek() != Tok::LBrace {
            return Err(self.unexpected(&format!("'{{' to open the body of procedure '{name}'")));
        }
        let body = self.block()?;
        Ok(Procedure { name, pos, body })
    }

    fn block(&mut self) -> Result<Vec<Stmt>> {
        let open = self.expect(Tok::LBrace, "'{'")?;
        let mut statements = Vec::new();
        loop {
            match self.peek() {
                Tok::RBrace => {
                    self.advance();
                    return Ok(statements);
                }
                Tok::Eof => return Err(Error::syntax(open, "this '{' is never closed")),
                _ => statements.push(self.statement()?),
            }
        }
    }

    fn statement(&mut self) -> Result<Stmt> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Echo(text) => {
                self.advance();
                Ok(Stmt::Echo { text, pos })
            }
            Tok::If => {
                self.advance();
                self.expect(Tok::LParen, "'(' after 'if'")?;
                let cond = self.expr()?;
                self.expect(Tok::RParen, "')' to close the condition")?;
                let then = self.block()?;
                let otherwise = if self.eat(&Tok::Else) {
                    if *self.peek() == Tok::If {
                        return Err(Error::syntax(self.pos(), "'else if' is not supported; put the second 'if' inside the else block"));
                    }
                    Some(self.block()?)
                } else {
                    None
                };
                Ok(Stmt::If { cond, then, otherwise, pos })
            }
            Tok::Ident(name) => {
                let statement = match self.peek_next() {
                    Tok::Assign => {
                        self.advance();
                        self.advance();
                        Stmt::Assign { name, pos, expr: self.expr()? }
                    }
                    Tok::LParen => Stmt::Call(self.call()?),
                    _ => {
                        self.advance();
                        return Err(self.unexpected(&format!("'=' or '(' after '{name}'")));
                    }
                };
                self.expect(Tok::Semicolon, "';' to end the statement")?;
                Ok(statement)
            }
            _ => Err(self.unexpected("a statement")),
        }
    }

    fn call(&mut self) -> Result<Call> {
        let pos = self.pos();
        let Tok::Ident(name) = self.advance().tok else {
            unreachable!("call() is only entered on an identifier");
        };
        self.expect(Tok::LParen, "'('")?;
        let mut args = Vec::new();
        if !self.eat(&Tok::RParen) {
            loop {
                args.push(self.expr()?);
                if self.eat(&Tok::RParen) {
                    break;
                }
                self.expect(Tok::Comma, "',' or ')' in the argument list")?;
            }
        }
        Ok(Call { name, args, pos })
    }

    fn expr(&mut self) -> Result<Expr> {
        self.binary_level(0)
    }

    /// Operators grouped by precedence, lowest first.
    const LEVELS: [&'static [(Tok, BinaryOp)]; 5] = [
        &[(Tok::Or, BinaryOp::Or)],
        &[(Tok::And, BinaryOp::And)],
        &[
            (Tok::Le, BinaryOp::Le),
            (Tok::Ne, BinaryOp::Ne),
            (Tok::Lt, BinaryOp::Lt),
            (Tok::Ge, BinaryOp::Ge),
            (Tok::Gt, BinaryOp::Gt),
            (Tok::Eq, BinaryOp::Eq),
        ],
        &[(Tok::Plus, BinaryOp::Add), (Tok::Minus, BinaryOp::Sub)],
        &[(Tok::Star, BinaryOp::Mul), (Tok::Slash, BinaryOp::Div)],
    ];

    fn binary_level(&mut self, level: usize) -> Result<Expr> {
        if level == Self::LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary_level(level + 1)?;
        while let Some((_, op)) = Self::LEVELS[level].iter().find(|(tok, _)| tok == self.peek()) {
            let pos = left.pos();
            self.advance();
            let right = self.binary_level(level + 1)?;
            left = Expr::Binary { op: *op, left: Box::new(left), right: Box::new(right), pos };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr> {
        let pos = self.pos();
        if self.eat(&Tok::Not) { Ok(Expr::Not(Box::new(self.factor()?), pos)) } else { self.factor() }
    }

    fn factor(&mut self) -> Result<Expr> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::LParen => {
                self.advance();
                let inner = self.expr()?;
                self.expect(Tok::RParen, "')'")?;
                Ok(inner)
            }
            Tok::Ident(name) => {
                if *self.peek_next() == Tok::LParen {
                    Ok(Expr::Call(self.call()?))
                } else {
                    self.advance();
                    Ok(Expr::Var(name, pos))
                }
            }
            Tok::Int(value) => {
                self.advance();
                Ok(Expr::Int(value, pos))
            }
            Tok::Double(value) => {
                self.advance();
                Ok(Expr::Double(value, pos))
            }
            Tok::Str(raw) => {
                self.advance();
                Ok(Expr::Str(Template::parse(&raw), pos))
            }
            Tok::True | Tok::False => Ok(Expr::Bool(self.advance().tok == Tok::True, pos)),
            _ => Err(self.unexpected("a value")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::ast::Part;

    fn only_statements(source: &str) -> Vec<Stmt> {
        let mut script = parse(source).unwrap();
        assert_eq!(script.procedures.len(), 1);
        script.procedures.remove(0).body
    }

    #[test]
    fn procedures_and_statement_kinds() {
        let script = parse(
            "// Requires Disk \"Disk\" As \"Pick one\"\n\
             Main\n{\n\tCommon();\n\t'Hello'\n\troot = GetPartitionRoot(\"Disk={Disk}\");\n}\n\
             Common { }\n",
        )
        .unwrap();
        assert_eq!(script.procedures.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Main", "Common"]);
        let main = &script.procedures[0].body;
        assert!(matches!(&main[0], Stmt::Call(c) if c.name == "Common" && c.args.is_empty()));
        assert!(matches!(&main[1], Stmt::Echo { text, .. } if text == "Hello"));
        let Stmt::Assign { name, expr: Expr::Call(call), .. } = &main[2] else { panic!("not an assignment") };
        assert_eq!((name.as_str(), call.name.as_str()), ("root", "GetPartitionRoot"));
        let Expr::Str(template, _) = &call.args[0] else { panic!("not a string") };
        assert_eq!(template.parts, [Part::Text("Disk=".into()), Part::Var("Disk".into())]);
    }

    #[test]
    fn if_else_with_nested_calls() {
        let body = only_statements("Main { if (GetDiskSize(Disk) < SizeFromString(\"{Size}GB\")) { A(); } else { Fail(\"no\"); } }");
        let Stmt::If { cond: Expr::Binary { op, left, right, .. }, then, otherwise, .. } = &body[0] else { panic!("not an if") };
        assert_eq!(*op, BinaryOp::Lt);
        assert!(matches!(&**left, Expr::Call(c) if c.name == "GetDiskSize"));
        assert!(matches!(&**right, Expr::Call(c) if c.name == "SizeFromString"));
        assert_eq!((then.len(), otherwise.as_ref().map(Vec::len)), (1, Some(1)));
    }

    #[test]
    fn precedence_and_grouping() {
        let body = only_statements("Main { x = 1 + 2 * 3 == 7 && !done || (a - b) / 2 > 0; }");
        let Stmt::Assign { expr: Expr::Binary { op: BinaryOp::Or, left, right, .. }, .. } = &body[0] else {
            panic!("'||' should bind loosest")
        };
        assert!(matches!(&**left, Expr::Binary { op: BinaryOp::And, .. }));
        assert!(matches!(&**right, Expr::Binary { op: BinaryOp::Gt, .. }));
    }

    #[test]
    fn syntax_errors_say_what_was_expected() {
        let cases = [
            ("Main { Foo() }", "';'"),
            ("Main { x = ; }", "a value"),
            ("Main { if (a) { } else if (b) { } }", "'else if'"),
            ("Main { Foo(1, ); }", "a value"),
            ("Main { x }", "'=' or '('"),
            ("Main {", "never closed"),
            ("{ }", "a procedure name"),
            ("Main Foo();", "'{'"),
        ];
        for (source, fragment) in cases {
            let message = parse(source).unwrap_err().to_string();
            assert!(message.contains(fragment), "{source:?} gave {message:?}, expected it to mention {fragment}");
        }
    }

    #[test]
    fn error_position_is_where_the_problem_is() {
        let err = parse("Main\n{\n\tFoo(\n}").unwrap_err();
        assert_eq!(err.pos(), Some(Pos::new(4, 1)));
    }
}
