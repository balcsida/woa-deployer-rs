//! Turns script text into tokens.

use crate::error::{Error, Pos, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    /// Raw text between double quotes, escapes not yet processed.
    Str(String),
    /// Text between single quotes.
    Echo(String),
    Int(i64),
    Double(f64),
    True,
    False,
    If,
    Else,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Colon,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Star,
    Slash,
    Eof,
}

impl Tok {
    /// How the token is named in error messages.
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(name) => format!("'{name}'"),
            Tok::Str(_) => "a string".into(),
            Tok::Echo(_) => "a message".into(),
            Tok::Int(i) => format!("'{i}'"),
            Tok::Double(d) => format!("'{d}d'"),
            Tok::Eof => "the end of the script".into(),
            other => format!("'{}'", other.symbol()),
        }
    }

    fn symbol(&self) -> &'static str {
        match self {
            Tok::True => "true",
            Tok::False => "false",
            Tok::If => "if",
            Tok::Else => "else",
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBrace => "{",
            Tok::RBrace => "}",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::Comma => ",",
            Tok::Semicolon => ";",
            Tok::Colon => ":",
            Tok::Assign => "=",
            Tok::Eq => "==",
            Tok::Ne => "!=",
            Tok::Lt => "<",
            Tok::Le => "<=",
            Tok::Gt => ">",
            Tok::Ge => ">=",
            Tok::And => "&&",
            Tok::Or => "||",
            Tok::Not => "!",
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            _ => "?",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>> {
    Lexer { chars: source.chars().collect(), i: 0, line: 1, col: 1 }.run()
}

struct Lexer {
    chars: Vec<char>,
    i: usize,
    line: u32,
    col: u32,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.i + ahead).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn pos(&self) -> Pos {
        Pos::new(self.line, self.col)
    }

    fn run(mut self) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.skip_blanks_and_comments();
            let pos = self.pos();
            let Some(c) = self.peek(0) else {
                tokens.push(Token { tok: Tok::Eof, pos });
                return Ok(tokens);
            };
            let tok = match c {
                '"' => self.string(pos)?,
                '\'' => self.echo(pos)?,
                c if c.is_ascii_digit() => self.number(pos)?,
                c if c.is_ascii_alphabetic() || c == '_' => self.word(),
                _ => self.symbol(pos)?,
            };
            tokens.push(Token { tok, pos });
        }
    }

    /// A comment starts with `//` at the start of a line or after white
    /// space, and runs to the end of the line. Requiring the white space
    /// keeps `https://...` inside a line intact, as the original tool does.
    fn skip_blanks_and_comments(&mut self) {
        loop {
            match self.peek(0) {
                Some('\u{feff}') => {
                    self.bump();
                }
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek(1) == Some('/') && self.after_blank() => {
                    while !matches!(self.peek(0), None | Some('\n')) {
                        self.bump();
                    }
                }
                _ => return,
            }
        }
    }

    fn after_blank(&self) -> bool {
        self.i == 0 || self.chars[self.i - 1].is_whitespace() || self.chars[self.i - 1] == '\u{feff}'
    }

    fn string(&mut self, start: Pos) -> Result<Tok> {
        self.bump();
        let mut raw = String::new();
        loop {
            match self.bump() {
                None => return Err(Error::syntax(start, "this string is never closed with a '\"'")),
                Some('"') if self.peek(0) == Some('"') => {
                    self.bump();
                    raw.push_str("\"\"");
                }
                Some('"') => return Ok(Tok::Str(raw)),
                Some(c) => raw.push(c),
            }
        }
    }

    fn echo(&mut self, start: Pos) -> Result<Tok> {
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                None => return Err(Error::syntax(start, "this message is never closed with a \"'\"")),
                Some('\'') => return Ok(Tok::Echo(text)),
                Some(c) => text.push(c),
            }
        }
    }

    fn number(&mut self, start: Pos) -> Result<Tok> {
        let mut text = String::new();
        while let Some(c) = self.peek(0).filter(char::is_ascii_digit) {
            text.push(c);
            self.bump();
        }
        let mut fractional = false;
        if self.peek(0) == Some('.') && self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
            fractional = true;
            text.push('.');
            self.bump();
            while let Some(c) = self.peek(0).filter(char::is_ascii_digit) {
                text.push(c);
                self.bump();
            }
        }
        let suffix = matches!(self.peek(0), Some('d' | 'D')) && !self.peek(1).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if suffix {
            self.bump();
            return text.parse().map(Tok::Double).map_err(|_| Error::syntax(start, format!("'{text}d' is not a valid number")));
        }
        if fractional {
            return Err(Error::syntax(start, format!("write decimal numbers with a 'd' suffix: {text}d")));
        }
        if self.peek(0).is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            return Err(Error::syntax(start, "a name cannot start with a digit"));
        }
        text.parse().map(Tok::Int).map_err(|_| Error::syntax(start, format!("the number {text} is too large")))
    }

    fn word(&mut self) -> Tok {
        let mut text = String::new();
        while let Some(c) = self.peek(0).filter(|c| c.is_ascii_alphanumeric() || *c == '_') {
            text.push(c);
            self.bump();
        }
        match text.as_str() {
            "if" => Tok::If,
            "else" => Tok::Else,
            "true" => Tok::True,
            "false" => Tok::False,
            _ => Tok::Ident(text),
        }
    }

    fn symbol(&mut self, pos: Pos) -> Result<Tok> {
        let c = self.bump().expect("caller checked a character is available");
        let pair = |lexer: &mut Self, second: char, double: Tok, single: Option<Tok>| {
            if lexer.peek(0) == Some(second) {
                lexer.bump();
                Ok(double)
            } else {
                single.ok_or_else(|| Error::syntax(pos, format!("unexpected character '{c}'")))
            }
        };
        match c {
            '(' => Ok(Tok::LParen),
            ')' => Ok(Tok::RParen),
            '{' => Ok(Tok::LBrace),
            '}' => Ok(Tok::RBrace),
            '[' => Ok(Tok::LBracket),
            ']' => Ok(Tok::RBracket),
            ',' => Ok(Tok::Comma),
            ';' => Ok(Tok::Semicolon),
            ':' => Ok(Tok::Colon),
            '+' => Ok(Tok::Plus),
            '-' => Ok(Tok::Minus),
            '*' => Ok(Tok::Star),
            '/' => Ok(Tok::Slash),
            '=' => pair(self, '=', Tok::Eq, Some(Tok::Assign)),
            '!' => pair(self, '=', Tok::Ne, Some(Tok::Not)),
            '<' => pair(self, '=', Tok::Le, Some(Tok::Lt)),
            '>' => pair(self, '=', Tok::Ge, Some(Tok::Gt)),
            '&' => pair(self, '&', Tok::And, None),
            '|' => pair(self, '|', Tok::Or, None),
            _ => Err(Error::syntax(pos, format!("unexpected character '{c}'"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(source: &str) -> Vec<Tok> {
        tokenize(source).unwrap().into_iter().map(|t| t.tok).collect()
    }

    fn ident(name: &str) -> Tok {
        Tok::Ident(name.into())
    }

    #[test]
    fn statement_tokens() {
        assert_eq!(
            toks("x = Foo(Disk, \"a\", 3);"),
            [
                ident("x"),
                Tok::Assign,
                ident("Foo"),
                Tok::LParen,
                ident("Disk"),
                Tok::Comma,
                Tok::Str("a".into()),
                Tok::Comma,
                Tok::Int(3),
                Tok::RParen,
                Tok::Semicolon,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn strings_keep_backslashes_and_doubled_quotes() {
        assert_eq!(toks(r#""{root}\""#), [Tok::Str(r"{root}\".into()), Tok::Eof]);
        assert_eq!(toks(r#""/d ""Menu"" x""#), [Tok::Str(r#"/d ""Menu"" x"#.into()), Tok::Eof]);
    }

    #[test]
    fn comments_need_a_blank_before_them() {
        assert_eq!(toks("// Requires Disk \"Disk\" As \"x\"\nMain"), [ident("Main"), Tok::Eof]);
        assert_eq!(toks("a; // trailing\nb"), [ident("a"), Tok::Semicolon, ident("b"), Tok::Eof]);
        // A URL inside a string is not a comment.
        assert_eq!(toks(r#""https://example.org/a.zip""#), [Tok::Str("https://example.org/a.zip".into()), Tok::Eof]);
        assert_eq!(toks("6/2"), [Tok::Int(6), Tok::Slash, Tok::Int(2), Tok::Eof]);
    }

    #[test]
    fn numbers_keywords_and_operators() {
        assert_eq!(toks("1.5d 2d 7"), [Tok::Double(1.5), Tok::Double(2.0), Tok::Int(7), Tok::Eof]);
        assert_eq!(toks("if else true false iffy"), [Tok::If, Tok::Else, Tok::True, Tok::False, ident("iffy"), Tok::Eof]);
        assert_eq!(
            toks("< <= > >= == != && || ! ="),
            [Tok::Lt, Tok::Le, Tok::Gt, Tok::Ge, Tok::Eq, Tok::Ne, Tok::And, Tok::Or, Tok::Not, Tok::Assign, Tok::Eof]
        );
    }

    #[test]
    fn echo_and_positions() {
        let tokens = tokenize("Main\n{\n\t'Deploying Windows'\n}").unwrap();
        assert_eq!(tokens[2].tok, Tok::Echo("Deploying Windows".into()));
        assert_eq!(tokens[2].pos, Pos::new(3, 2));
    }

    #[test]
    fn errors_point_at_the_problem() {
        let err = tokenize("x = \"abc").unwrap_err();
        assert_eq!(err.pos(), Some(Pos::new(1, 5)));
        assert!(tokenize("x = 1.5;").is_err());
        assert!(tokenize("a & b").is_err());
        assert!(tokenize("a # b").is_err());
    }
}
