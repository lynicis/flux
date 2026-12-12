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

#[derive(Clone, Copy)]
enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    String(&'a str),
    Symbol(&'a str),
    End,
}

impl std::fmt::Display for Token<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Word(s) | Self::Number(s) | Self::String(s) | Self::Symbol(s) => {
                write!(f, "`{s}`")
            }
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
        .trim_end_matches('\r')
        .trim_matches([' ', '\t'])
        .split_once('.')
        .is_some_and(|(major, minor)| {
            [major, minor]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn lex<'a>(path: &Path, mut source: &'a str) -> Result<Vec<(usize, Token<'a>)>> {
    let mut tokens = Vec::new();
    let mut line = 1;
    while let Some(&first) = source.as_bytes().first() {
        let at = line;
        let error = |message| diagnostic(path, at, message);
        let token = match first {
            b'\n' => {
                line += 1;
                source = &source[1..];
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                source = &source[1..];
                continue;
            }
            b'/' if source.starts_with("//") => {
                let end = source.find('\n').unwrap_or(source.len());
                if tokens.is_empty() && is_language_version_comment(&source[2..end]) {
                    return Err(error("Dart language-version overrides are unsupported"));
                }
                source = &source[end..];
                continue;
            }
            b'/' if source.starts_with("/*") => {
                let mut depth = 1;
                let bytes = source.as_bytes();
                let mut i = 2;
                while depth != 0 {
                    match bytes.get(i..) {
                        Some([b'/', b'*', ..]) => {
                            depth += 1;
                            i += 2;
                        }
                        Some([b'*', b'/', ..]) => {
                            depth -= 1;
                            i += 2;
                        }
                        Some([b'\n', ..]) => {
                            line += 1;
                            i += 1;
                        }
                        Some([_, ..]) => i += 1,
                        _ => return Err(error("unterminated block comment")),
                    }
                }
                source = &source[i..];
                continue;
            }
            b'\'' | b'"' => {
                if source.as_bytes().get(..3) == Some(&[first; 3]) {
                    return Err(error("multiline strings are unsupported"));
                }
                let i = source.as_bytes()[1..]
                    .iter()
                    .position(|&b| matches!(b, b'\\' | b'$' | b'\n' | b'\r') || b == first)
                    .ok_or_else(|| error("unterminated string"))?
                    + 1;
                if source.as_bytes()[i] != first {
                    return Err(error(
                        "string escapes, interpolation, and multiline strings are unsupported",
                    ));
                }
                let text = &source[1..i];
                source = &source[i + 1..];
                tokens.push((at, Token::String(text)));
                continue;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => {
                let n = source
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
                    .count();
                Token::Word(&source[..n])
            }
            b'0'..=b'9' => {
                let n = source.bytes().take_while(u8::is_ascii_digit).count();
                Token::Number(&source[..n])
            }
            _ if source.starts_with("++") || source.starts_with("--") => {
                bail!(diagnostic(
                    path,
                    line,
                    format_args!("unsupported operator `{}`", &source[..2])
                ));
            }
            _ => {
                let n = match source.as_bytes() {
                    [b'=', b'=' | b'>', ..] | [b'!', b'=', ..] => 2,
                    [
                        b'(' | b')' | b'{' | b'}' | b';' | b',' | b'=' | b'+' | b'-' | b'*' | b'!'
                        | b'%',
                        ..,
                    ] => 1,
                    _ => bail!(diagnostic(
                        path,
                        line,
                        format_args!("unsupported character {:?}", source.chars().next().unwrap())
                    )),
                };
                Token::Symbol(&source[..n])
            }
        };
        let s = match token {
            Token::Word(s) | Token::Number(s) | Token::Symbol(s) => s,
            _ => unreachable!(),
        };
        source = &source[s.len()..];
        tokens.push((at, token));
    }
    tokens.push((line, Token::End));
    Ok(tokens)
}

pub(super) fn parse(path: &Path, source: &str) -> Result<Library> {
    let tokens = lex(path, source.strip_prefix('\u{feff}').unwrap_or(source))?;
    let mut parser = Parser {
        path,
        tokens: &tokens,
        pos: 0,
    };
    if parser.eat("library") && !parser.eat(";") {
        parser.name()?;
        parser.need(";")?;
    }
    let mut directives = Vec::new();
    loop {
        let export = parser.eat("export");
        if !export && !parser.eat("import") {
            break;
        }
        let (line, token) = parser.peek();
        let Token::String(uri) = token else {
            return Err(parser.expected("an import or export URI string"));
        };
        parser.pos += 1;
        parser.need(";")?;
        directives.push(Directive {
            line,
            uri: uri.to_owned(),
            export,
        });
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
    tokens: &'a [(usize, Token<'a>)],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> (usize, Token<'a>) {
        self.tokens[self.pos]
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
        if matches!(self.peek().1, Token::Word(s) | Token::Symbol(s) if s == text) {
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
            let kind = if self.eat("return") {
                if self.eat(";") {
                    stmts.push(Stmt {
                        line,
                        kind: Statement::Return(None),
                    });
                    continue;
                }
                Statement::Return(Some(self.expr(0, depth)?))
            } else if self.eat("late") {
                let ty = self.ty()?;
                if ty == Type::Void {
                    return Err(self.expected("a non-void local type"));
                }
                Statement::Local {
                    declared: Some(ty),
                    name: self.name()?,
                    initializer: None,
                    mutable: true,
                }
            } else if self.eat("var") {
                self.local(None, true, depth)?
            } else {
                let final_ = self.eat("final");
                if matches!(self.peek().1, Token::Word("int" | "bool" | "String")) {
                    let ty = self.ty()?;
                    self.local(Some(ty), !final_, depth)?
                } else if final_ {
                    self.local(None, false, depth)?
                } else if matches!(self.peek().1, Token::Word(_))
                    && matches!(self.tokens.get(self.pos + 1), Some((_, Token::Symbol("="))))
                {
                    let name = self.name()?;
                    self.need("=")?;
                    Statement::Assign(name, self.expr(0, depth)?)
                } else {
                    Statement::Eval(self.expr(0, depth)?)
                }
            };
            self.need(";")?;
            stmts.push(Stmt { line, kind });
        }
        Ok(stmts)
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

    fn expr(&mut self, min: u8, depth: usize) -> Result<Expr> {
        let (line, token) = self.peek();
        let start = self.pos;
        if depth >= 64 {
            bail!(diagnostic(
                self.path,
                line,
                "expression nesting limit exceeded"
            ));
        }
        let kind = match token {
            Token::String(s) => {
                let value = Value::String(s.into());
                self.pos += 1;
                Expression::Literal(value)
            }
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
                let value = Value::Bool(s == "true");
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
                    Expression::Negate(Box::new(self.expr(4, depth + 1)?))
                }
            }
            Token::Symbol("!") => {
                self.pos += 1;
                Expression::Not(Box::new(self.expr(4, depth + 1)?))
            }
            Token::Symbol("(") => {
                self.pos += 1;
                if self.eat(")") {
                    Expression::Callback(self.block(depth + 1)?)
                } else {
                    let expr = self.expr(0, depth + 1)?;
                    self.need(")")?;
                    expr.kind
                }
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
        let mut expr = Expr { line, kind };
        loop {
            let (op, precedence) = match self.peek().1 {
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
            if precedence == 1 {
                break;
            } // Dart equality operators don't chain.
        }
        Ok(expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
