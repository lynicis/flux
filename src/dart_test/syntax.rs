//! Parse the whole library before execution; there is no recovery that skips unsupported syntax.

use anyhow::{Result, bail};
use std::path::Path;

pub(super) fn diagnostic(
    path: &Path,
    line: usize,
    message: impl std::fmt::Display,
) -> anyhow::Error {
    anyhow::anyhow!("{}:{line}: {message}", path.display())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Type {
    Int,
    Bool,
    String,
    Void,
}

impl std::fmt::Display for Type {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Int => "int",
            Self::Bool => "bool",
            Self::String => "String",
            Self::Void => "void",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Value {
    Int(i64),
    Bool(bool),
    String(String),
    Void,
}

impl Value {
    pub(super) fn ty(&self) -> Type {
        match self {
            Self::Int(_) => Type::Int,
            Self::Bool(_) => Type::Bool,
            Self::String(_) => Type::String,
            Self::Void => Type::Void,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Int(n) => n.fmt(f),
            Self::Bool(b) => b.fmt(f),
            Self::String(s) => write!(f, "{s:?}"),
            Self::Void => f.write_str("void"),
        }
    }
}

pub(super) struct Library {
    pub(super) directives: Vec<Directive>,
    pub(super) functions: Vec<Function>,
}

pub(super) struct Directive {
    pub(super) line: usize,
    pub(super) uri: String,
    pub(super) export: bool,
}

pub(super) struct Function {
    pub(super) line: usize,
    pub(super) name: String,
    pub(super) params: Vec<(Type, String)>,
    pub(super) result: Type,
    pub(super) body: Vec<Stmt>,
}

pub(super) struct Stmt {
    pub(super) line: usize,
    pub(super) kind: Statement,
}

pub(super) enum Statement {
    Local {
        declared: Option<Type>,
        name: String,
        initializer: Option<Expr>,
        mutable: bool,
    },
    Assign(String, Expr),
    Return(Option<Expr>),
    Eval(Expr),
}

pub(super) struct Expr {
    pub(super) line: usize,
    pub(super) kind: Expression,
}

pub(super) enum Expression {
    Literal(Value),
    Local(String),
    Call(String, Vec<Expr>),
    Callback(Vec<Stmt>),
    Negate(Box<Expr>),
    Not(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    Eq,
    Ne,
    Add,
    Sub,
    Mul,
    Modulo,
}

enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    String(String),
    Symbol(&'a str),
    End,
}

impl std::fmt::Display for Token<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Word(s) | Self::Number(s) | Self::Symbol(s) => write!(f, "`{s}`"),
            Self::String(s) => write!(f, "{s:?}"),
            Self::End => f.write_str("end of file"),
        }
    }
}

fn is_language_version_comment(comment: &str) -> bool {
    let Some(version) = comment
        .trim_start_matches([' ', '\t'])
        .strip_prefix("@dart")
        .and_then(|rest| rest.trim_start_matches([' ', '\t']).strip_prefix('='))
    else {
        return false;
    };
    version
        .trim_matches([' ', '\t'])
        .split_once('.')
        .is_some_and(|(major, minor)| {
            [major, minor]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn lex_string<'a>(path: &Path, line: usize, source: &'a str) -> Result<(String, &'a str)> {
    let (raw, quoted) = match source.strip_prefix('r') {
        Some(quoted) => (true, quoted),
        None => (false, source),
    };
    let quote = char::from(quoted.as_bytes()[0]);
    let body = &quoted[1..];
    let error = |message| diagnostic(path, line, message);
    if body.as_bytes().starts_with(&[quote as u8; 2]) {
        return Err(error("multiline strings are unsupported"));
    }

    let mut text = String::new();
    let mut chars = body.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            ch if ch == quote => return Ok((text, &body[i + 1..])),
            '\n' | '\r' => return Err(error("multiline strings are unsupported")),
            '$' if !raw => return Err(error("string interpolation is unsupported")),
            '\\' if !raw => match chars.next() {
                Some((_, ch @ ('\\' | '\'' | '"' | '$'))) => text.push(ch),
                Some((_, '\n' | '\r')) => {
                    return Err(error("multiline strings are unsupported"));
                }
                Some(_) => return Err(error("unsupported string escape")),
                None => return Err(error("unterminated string")),
            },
            _ => text.push(ch),
        }
    }
    Err(error("unterminated string"))
}

fn skip_block_comment<'a>(source: &'a str, line: &mut usize) -> Option<&'a str> {
    let mut depth = 1;
    let mut i = 2;
    while depth != 0 {
        match &source.as_bytes()[i..] {
            [b'/', b'*', ..] => {
                depth += 1;
                i += 2;
            }
            [b'*', b'/', ..] => {
                depth -= 1;
                i += 2;
            }
            [b'\r', b'\n', ..] => i += 1,
            [b'\r' | b'\n', ..] => {
                *line += 1;
                i += 1;
            }
            [_, ..] => i += 1,
            [] => return None,
        }
    }
    Some(&source[i..])
}

fn lex<'a>(path: &Path, mut source: &'a str) -> Result<Vec<(usize, Token<'a>)>> {
    let mut tokens = Vec::new();
    let mut line = 1;
    loop {
        let (token, rest) = match source.as_bytes() {
            [] => break,
            [b'\r' | b'\n', ..] => {
                line += 1;
                source = &source[if source.starts_with("\r\n") { 2 } else { 1 }..];
                continue;
            }
            [b' ' | b'\t', ..] => {
                source = &source[1..];
                continue;
            }
            [b'/', b'/', ..] => {
                let end = source.find(['\r', '\n']).unwrap_or(source.len());
                if tokens.is_empty() && is_language_version_comment(&source[2..end]) {
                    return Err(diagnostic(
                        path,
                        line,
                        "Dart language-version overrides are unsupported",
                    ));
                }
                source = &source[end..];
                continue;
            }
            [b'/', b'*', ..] => {
                let start = line;
                source = skip_block_comment(source, &mut line)
                    .ok_or_else(|| diagnostic(path, start, "unterminated block comment"))?;
                continue;
            }
            [b'r', b'\'' | b'"', ..] | [b'\'' | b'"', ..] => {
                let (text, rest) = lex_string(path, line, source)?;
                (Token::String(text), rest)
            }
            [b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$', ..] => {
                let n = source
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
                    .count();
                (Token::Word(&source[..n]), &source[n..])
            }
            [b'0'..=b'9', ..] => {
                let n = source.bytes().take_while(u8::is_ascii_digit).count();
                (Token::Number(&source[..n]), &source[n..])
            }
            [b'+', b'+', ..] | [b'-', b'-', ..] => bail!(diagnostic(
                path,
                line,
                format_args!("unsupported operator `{}`", &source[..2])
            )),
            [b'=', b'=' | b'>', ..] | [b'!', b'=', ..] => {
                (Token::Symbol(&source[..2]), &source[2..])
            }
            [
                b'(' | b')' | b'{' | b'}' | b';' | b',' | b'.' | b'=' | b'+' | b'-' | b'*' | b'!'
                | b'%',
                ..,
            ] => (Token::Symbol(&source[..1]), &source[1..]),
            _ => bail!(diagnostic(
                path,
                line,
                format_args!("unsupported character {:?}", source.chars().next().unwrap())
            )),
        };
        tokens.push((line, token));
        source = rest;
    }
    tokens.push((line, Token::End));
    Ok(tokens)
}

pub(super) fn parse(path: &Path, source: &str) -> Result<Library> {
    let mut parser = Parser {
        path,
        tokens: lex(path, source.strip_prefix('\u{feff}').unwrap_or(source))?,
        pos: 0,
    };
    if parser.eat("library") && !parser.eat(";") {
        parser.name()?;
        while parser.eat(".") {
            parser.name()?;
        }
        parser.need(";")?;
    }
    let mut directives = Vec::new();
    loop {
        let export = parser.eat("export");
        if !export && !parser.eat("import") {
            break;
        }
        let line = parser.peek().0;
        let uri = parser.string("an import or export URI string")?;
        parser.need(";")?;
        directives.push(Directive { line, uri, export });
    }
    let mut functions = Vec::new();
    while !matches!(parser.peek().1, Token::End) {
        functions.push(parser.function()?);
    }
    Ok(Library {
        directives,
        functions,
    })
}

struct Parser<'a> {
    path: &'a Path,
    tokens: Vec<(usize, Token<'a>)>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> (usize, &Token<'a>) {
        let (line, token) = &self.tokens[self.pos];
        (*line, token)
    }

    fn expected(&self, expected: &str) -> anyhow::Error {
        let (line, token) = self.peek();
        diagnostic(
            self.path,
            line,
            format_args!("expected {expected}, found {token} (unsupported or invalid Dart)"),
        )
    }

    fn eat(&mut self, text: &str) -> bool {
        if matches!(self.peek().1, Token::Word(s) | Token::Symbol(s) if *s == text) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn need(&mut self, text: &str) -> Result<()> {
        if self.eat(text) {
            Ok(())
        } else {
            Err(self.expected(&format!("`{text}`")))
        }
    }

    fn string(&mut self, expected: &str) -> Result<String> {
        let Token::String(text) = &mut self.tokens[self.pos].1 else {
            return Err(self.expected(expected));
        };
        self.pos += 1;
        Ok(std::mem::take(text))
    }

    fn ty(&mut self) -> Result<Type> {
        let ty = match self.peek().1 {
            Token::Word("int") => Type::Int,
            Token::Word("bool") => Type::Bool,
            Token::Word("String") => Type::String,
            Token::Word("void") => Type::Void,
            _ => return Err(self.expected("a supported type (`int`, `bool`, `String`, `void`)")),
        };
        self.pos += 1;
        Ok(ty)
    }

    fn name(&mut self) -> Result<String> {
        // Include contextual keywords and core type names to keep name/type lookup unambiguous.
        const RESERVED: &str = "abstract as assert async augment await base bool break case catch class const continue covariant default deferred do dynamic else enum export extends extension external factory false final finally for Function get hide if implements import in int interface is late library macro mixin native new null of on operator part required rethrow return sealed set show static String super switch sync this throw true try type typedef var void when while with yield";
        let Token::Word(name) = self.peek().1 else {
            return Err(self.expected("an identifier"));
        };
        let name = *name;
        if name == "_" || RESERVED.split_ascii_whitespace().any(|word| word == name) {
            return Err(self.expected("a supported identifier"));
        }
        let name = name.to_owned();
        self.pos += 1;
        Ok(name)
    }

    fn comma_list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut items = Vec::new();
        while !self.eat(")") {
            items.push(item(self)?);
            if !self.eat(",") {
                self.need(")")?;
                break;
            }
        }
        Ok(items)
    }

    fn function(&mut self) -> Result<Function> {
        let line = self.peek().0;
        let result = self.ty()?;
        let name = self.name()?;
        self.need("(")?;
        let params = self.comma_list(|p| {
            let ty = p.ty()?;
            if ty == Type::Void {
                return Err(p.expected("a non-void parameter"));
            }
            Ok((ty, p.name()?))
        })?;
        let body = if result != Type::Void && self.eat("=>") {
            let value = self.expr(0, 0)?;
            self.need(";")?;
            vec![Stmt {
                line: value.line,
                kind: Statement::Return(Some(value)),
            }]
        } else {
            self.block(0)?
        };
        Ok(Function {
            line,
            name,
            params,
            result,
            body,
        })
    }

    fn block(&mut self, depth: usize) -> Result<Vec<Stmt>> {
        self.need("{")?;
        let mut stmts = Vec::new();
        while !self.eat("}") {
            let line = self.peek().0;
            let kind = self.statement(depth)?;
            self.need(";")?;
            stmts.push(Stmt { line, kind });
        }
        Ok(stmts)
    }

    fn statement(&mut self, depth: usize) -> Result<Statement> {
        if self.eat("return") {
            let value = match self.peek().1 {
                Token::Symbol(";") => None,
                _ => Some(self.expr(0, depth)?),
            };
            return Ok(Statement::Return(value));
        }
        if self.eat("late") {
            let ty = self.ty()?;
            if ty == Type::Void {
                return Err(self.expected("a non-void local type"));
            }
            return Ok(Statement::Local {
                declared: Some(ty),
                name: self.name()?,
                initializer: None,
                mutable: true,
            });
        }
        if self.eat("var") {
            return self.local(None, true, depth);
        }
        let is_final = self.eat("final");
        if matches!(self.peek().1, Token::Word("int" | "bool" | "String")) {
            let ty = self.ty()?;
            return self.local(Some(ty), !is_final, depth);
        }
        if is_final {
            return self.local(None, false, depth);
        }
        if matches!(
            &self.tokens[self.pos..],
            [(_, Token::Word(_)), (_, Token::Symbol("=")), ..]
        ) {
            let name = self.name()?;
            self.need("=")?;
            return Ok(Statement::Assign(name, self.expr(0, depth)?));
        }
        Ok(Statement::Eval(self.expr(0, depth)?))
    }

    fn local(&mut self, declared: Option<Type>, mutable: bool, depth: usize) -> Result<Statement> {
        let name = self.name()?;
        self.need("=")?;
        Ok(Statement::Local {
            declared,
            name,
            initializer: Some(self.expr(0, depth)?),
            mutable,
        })
    }

    fn prefix(&mut self, depth: usize) -> Result<Expr> {
        let (line, token) = self.peek();
        if depth >= 64 {
            bail!(diagnostic(
                self.path,
                line,
                "expression nesting limit exceeded"
            ));
        }
        let kind = match token {
            Token::String(_) => Expression::Literal(Value::String(self.string("a string")?)),
            Token::Number(n) => {
                let n = n.parse().map_err(|_| {
                    diagnostic(
                        self.path,
                        line,
                        "integer literal exceeds signed 64-bit range",
                    )
                })?;
                self.pos += 1;
                Expression::Literal(Value::Int(n))
            }
            Token::Word(s @ ("true" | "false")) => {
                let value = Value::Bool(*s == "true");
                self.pos += 1;
                Expression::Literal(value)
            }
            Token::Symbol("-") => {
                self.pos += 1;
                // The magnitude of the minimum signed value cannot be parsed as an i64.
                if matches!(self.peek().1, Token::Number(n) if n.trim_start_matches('0') == "9223372036854775808")
                {
                    self.pos += 1;
                    Expression::Literal(Value::Int(i64::MIN))
                } else {
                    Expression::Negate(Box::new(self.prefix(depth + 1)?))
                }
            }
            Token::Symbol("!") => {
                self.pos += 1;
                Expression::Not(Box::new(self.prefix(depth + 1)?))
            }
            Token::Symbol("(") => {
                self.pos += 1;
                if !self.eat(")") {
                    let expr = self.expr(0, depth + 1)?;
                    self.need(")")?;
                    return Ok(expr);
                }
                Expression::Callback(self.block(depth + 1)?)
            }
            Token::Word(_) => {
                let name = self.name()?;
                if self.eat("(") {
                    Expression::Call(name, self.comma_list(|p| p.expr(0, depth + 1))?)
                } else {
                    Expression::Local(name)
                }
            }
            _ => return Err(self.expected("a supported expression")),
        };
        Ok(Expr { line, kind })
    }

    fn expr(&mut self, min: u8, depth: usize) -> Result<Expr> {
        let start = self.pos;
        let mut expr = self.prefix(depth)?;
        loop {
            let (line, token) = self.peek();
            let (op, precedence) = match token {
                Token::Symbol("==") => (Op::Eq, 1),
                Token::Symbol("!=") => (Op::Ne, 1),
                Token::Symbol("+") => (Op::Add, 2),
                Token::Symbol("-") => (Op::Sub, 2),
                Token::Symbol("*") => (Op::Mul, 3),
                Token::Symbol("%") => (Op::Modulo, 3),
                _ => break,
            };
            if precedence < min {
                break;
            }
            if self.pos - start >= 128 {
                bail!(diagnostic(
                    self.path,
                    line,
                    "expression chain limit exceeded"
                ));
            }
            self.pos += 1;
            let right = self.expr(precedence + 1, depth + 1)?;
            expr = Expr {
                line,
                kind: Expression::Binary(op, Box::new(expr), Box::new(right)),
            };
            // Dart equality operators don't chain.
            if matches!(op, Op::Eq | Op::Ne) {
                break;
            }
        }
        Ok(expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_string_ending_with_a_backslash_at_eof() {
        let error = parse(Path::new("suite.dart"), "void main() { 'unfinished\\")
            .err()
            .expect("unterminated string");
        assert!(
            error
                .to_string()
                .contains("suite.dart:1: unterminated string"),
            "{error}"
        );
    }

    #[test]
    fn line_comments_end_at_cr_lf_or_crlf_without_hiding_source() {
        let path = Path::new("suite.dart");
        for newline in ["\r", "\n", "\r\n"] {
            let source = format!("void main() {{}} // note{newline}class Unsupported {{}}");
            let error = parse(path, &source).err().expect("unsupported class");
            assert!(error.to_string().starts_with("suite.dart:2:"), "{error}");
        }
    }

    #[test]
    fn block_comments_count_cr_lf_or_crlf_as_one_line_break() {
        let path = Path::new("suite.dart");
        for newline in ["\r", "\n", "\r\n"] {
            let source = format!("/* note{newline}*/ class Unsupported {{}}");
            let error = parse(path, &source).err().expect("unsupported class");
            assert!(error.to_string().starts_with("suite.dart:2:"), "{error}");
        }
    }

    #[test]
    fn accepts_dots_only_between_library_name_segments() {
        let path = Path::new("suite.dart");
        for name in ["", "example", "example.src.calculator"] {
            assert!(parse(path, &format!("library {name}; void main() {{}}")).is_ok());
        }
        for name in [".example", "example.", "example..calculator", "example.1"] {
            assert!(parse(path, &format!("library {name}; void main() {{}}")).is_err());
        }
        assert!(parse(path, "int f() => value.member;").is_err());
    }

    #[test]
    fn accepts_the_minimum_signed_decimal_literal_but_rejects_out_of_range_literals() {
        let path = Path::new("suite.dart");
        let parsed = parse(path, "int minimum() => -9223372036854775808;").unwrap();
        let Statement::Return(Some(expr)) = &parsed.functions[0].body[0].kind else {
            panic!("expected a return expression");
        };
        assert!(matches!(
            expr.kind,
            Expression::Literal(Value::Int(i64::MIN))
        ));
        for literal in ["9223372036854775808", "-9223372036854775809"] {
            let error = parse(path, &format!("int tooBig() => {literal};"))
                .err()
                .expect("literal should be rejected");
            assert!(error.to_string().contains("exceeds signed 64-bit range"));
        }
    }

    #[test]
    fn rejects_only_leading_language_version_comments() {
        let path = Path::new("suite.dart");
        assert!(
            parse(
                path,
                "/// @dart = 2.19\n\
                 // @dart format notes\n\
                 // @dart = 2.19.0\n\
                 void main() { // @dart = 2.19\n\
                 // @dart format notes inside main\n}",
            )
            .is_ok()
        );
        for directive in ["// @dart = 2.19\n", "// note\n//\t@dart\t=\t2.19 \r\n"] {
            let error = parse(path, &format!("{directive}void main() {{}}"))
                .err()
                .expect("leading language version directive should be rejected");
            assert!(
                error
                    .to_string()
                    .contains("language-version overrides are unsupported")
            );
        }
    }
}
