#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "every token the grammar does not allow is a syntax error"
)]

use std::collections::{VecDeque, btree_map::Entry};

use super::{
    ast::{
        AttrDef, AttrKind, AttrName, Attrs, BinaryOp, DynamicAttr, Expr, Formal, Formals, Lambda,
    },
    indent::{self, Part},
    lexer::{Lexer, Token},
};
use crate::{
    error::{Error, Result},
    path,
    pos::{Pos, Source, Sources},
    symbol::{Symbol, Symbols, WellKnown},
};

pub struct Options<'o> {
    pub base: &'o [u8],
    pub home: Option<&'o [u8]>,
    pub pipe_operators: bool,
}

struct Parser<'t, 'o> {
    lexer: Lexer<'t>,
    ahead: VecDeque<(Pos, Token<'t>)>,
    symbols: &'o Symbols<'t>,
    known: &'o WellKnown,
    sources: &'o Sources<'t>,
    options: &'o Options<'o>,
}

pub fn parse<'t>(
    source: Source<'t>,
    symbols: &Symbols<'t>,
    known: &WellKnown,
    sources: &Sources<'t>,
    options: &Options<'_>,
) -> Result<Expr> {
    let mut parser = Parser {
        lexer: Lexer::new(source, options.pipe_operators),
        ahead: VecDeque::new(),
        symbols,
        known,
        sources,
        options,
    };
    let expr = parser.expr()?;
    parser.expect(&Token::Eof)?;
    Ok(expr)
}

#[derive(Clone, Copy)]
enum Infix {
    Binary(BinaryOp),
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Add,
    Sub,
    Mul,
    Div,
    HasAttr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Assoc {
    Left,
    Right,
    None,
}

const NOT: u8 = 7;
const NEGATE: u8 = 12;

fn infix(token: &Token<'_>) -> Option<(u8, Assoc, Infix)> {
    let binary = Infix::Binary;
    Some(match token {
        Token::Implies => (1, Assoc::Right, binary(BinaryOp::Implies)),
        Token::OrOr => (2, Assoc::Left, binary(BinaryOp::Or)),
        Token::And => (3, Assoc::Left, binary(BinaryOp::And)),
        Token::Eq => (4, Assoc::None, binary(BinaryOp::Eq)),
        Token::NotEq => (4, Assoc::None, binary(BinaryOp::NotEq)),
        Token::Char(b'<') => (5, Assoc::None, Infix::Less),
        Token::Char(b'>') => (5, Assoc::None, Infix::Greater),
        Token::LessEq => (5, Assoc::None, Infix::LessEq),
        Token::GreaterEq => (5, Assoc::None, Infix::GreaterEq),
        Token::Update => (6, Assoc::Right, binary(BinaryOp::Update)),
        Token::Char(b'+') => (8, Assoc::Left, Infix::Add),
        Token::Char(b'-') => (8, Assoc::Left, Infix::Sub),
        Token::Char(b'*') => (9, Assoc::Left, Infix::Mul),
        Token::Char(b'/') => (9, Assoc::Left, Infix::Div),
        Token::Concat => (10, Assoc::Right, binary(BinaryOp::ConcatLists)),
        Token::Char(b'?') => (11, Assoc::Left, Infix::HasAttr),
        _ => return None,
    })
}

fn call(pos: Pos, fun: Expr, arg: Expr) -> Expr {
    if let Expr::Call { pos, fun, mut args } = fun {
        args.push(arg);
        Expr::Call { pos, fun, args }
    } else {
        Expr::Call {
            pos,
            fun: Box::new(fun),
            args: vec![arg],
        }
    }
}

fn starts_simple(token: &Token<'_>) -> bool {
    matches!(
        token,
        Token::Id(_)
            | Token::Int(_)
            | Token::Float(_)
            | Token::Quote
            | Token::IndentOpen
            | Token::Path(_)
            | Token::HomePath(_)
            | Token::SearchPath(_)
            | Token::Uri(_)
            | Token::Let
            | Token::Rec
            | Token::Char(b'(' | b'{' | b'[')
    )
}

impl<'t> Parser<'t, '_> {
    fn peek_at(&mut self, index: usize) -> Result<&(Pos, Token<'t>)> {
        while self.ahead.len() <= index {
            let token = self.lexer.next()?;
            self.ahead.push_back(token);
        }
        self.ahead
            .get(index)
            .ok_or_else(|| Error::parse(Pos::NONE, "syntax error"))
    }

    fn peek(&mut self) -> Result<&Token<'t>> {
        Ok(&self.peek_at(0)?.1)
    }

    fn pos(&mut self) -> Result<Pos> {
        Ok(self.peek_at(0)?.0)
    }

    fn advance(&mut self) -> Result<(Pos, Token<'t>)> {
        match self.ahead.pop_front() {
            Some(token) => Ok(token),
            None => self.lexer.next(),
        }
    }

    fn eat(&mut self, token: &Token<'_>) -> Result<bool> {
        let found = self.peek()? == token;
        if found {
            self.advance()?;
        }
        Ok(found)
    }

    fn unexpected<T>(&mut self) -> Result<T> {
        let (pos, token) = self.advance()?;
        Err(Error::parse(
            pos,
            format!("syntax error, unexpected {}", describe(&token)),
        ))
    }

    fn expect(&mut self, token: &Token<'_>) -> Result<()> {
        if self.eat(token)? {
            return Ok(());
        }
        let (pos, found) = self.advance()?;
        Err(Error::parse(
            pos,
            format!(
                "syntax error, unexpected {}, expecting {}",
                describe(&found),
                describe(token)
            ),
        ))
    }

    fn expr(&mut self) -> Result<Expr> {
        let (pos, token) = self.peek_at(0)?.clone();
        match token {
            Token::Id(_) => match self.peek_at(1)?.1 {
                Token::Char(b':') => {
                    let arg = self.identifier()?;
                    self.lambda(pos, Some(arg), None)
                }
                Token::Char(b'@') => {
                    let arg = self.identifier()?;
                    self.advance()?;
                    let formals = self.formals()?;
                    self.lambda(pos, Some(arg), Some(formals))
                }
                _ => self.pipes(),
            },
            Token::Char(b'{') if self.starts_formals()? => {
                let formals = self.formals()?;
                let arg = if self.eat(&Token::Char(b'@'))? {
                    Some(self.identifier()?)
                } else {
                    None
                };
                self.lambda(pos, arg, Some(formals))
            }
            Token::Assert => {
                self.advance()?;
                let condition = self.expr()?;
                self.expect(&Token::Char(b';'))?;
                let body = self.expr()?;
                Ok(Expr::Assert(pos, Box::new(condition), Box::new(body)))
            }
            Token::With => {
                self.advance()?;
                let attrs = self.expr()?;
                self.expect(&Token::Char(b';'))?;
                let body = self.expr()?;
                Ok(Expr::With(pos, Box::new(attrs), Box::new(body)))
            }
            Token::Let if self.peek_at(1)?.1 != Token::Char(b'{') => {
                self.advance()?;
                let attrs = self.bindings(&Token::In)?;
                if !attrs.dynamic.is_empty() {
                    return Err(Error::parse(pos, "dynamic attributes not allowed in let"));
                }
                let body = self.expr()?;
                Ok(Expr::Let(Box::new(attrs), Box::new(body)))
            }
            Token::If => {
                self.advance()?;
                let condition = self.expr()?;
                self.expect(&Token::Then)?;
                let then = self.expr()?;
                self.expect(&Token::Else)?;
                let otherwise = self.expr()?;
                Ok(Expr::If(
                    pos,
                    Box::new(condition),
                    Box::new(then),
                    Box::new(otherwise),
                ))
            }
            _ => self.pipes(),
        }
    }

    fn lambda(&mut self, pos: Pos, arg: Option<Symbol>, formals: Option<Formals>) -> Result<Expr> {
        self.expect(&Token::Char(b':'))?;
        if let Some(formals) = &formals {
            self.check_formals(pos, arg, formals)?;
        }
        let body = self.expr()?;
        Ok(Expr::Lambda(Box::new(Lambda {
            pos,
            arg,
            formals,
            body,
        })))
    }

    fn check_formals(&self, pos: Pos, arg: Option<Symbol>, formals: &Formals) -> Result<()> {
        let duplicate = |pos, name| {
            Error::parse(
                pos,
                format!(
                    "duplicate formal function argument '{}'",
                    self.symbols.show(name)
                ),
            )
        };
        let mut names: Vec<_> = formals.formals.iter().map(|f| (f.name, f.pos)).collect();
        names.sort_unstable();
        for pair in names.windows(2) {
            if let [(first, _), (second, pos)] = pair
                && first == second
            {
                return Err(duplicate(*pos, *second));
            }
        }
        match arg {
            Some(arg) if formals.formals.iter().any(|f| f.name == arg) => Err(duplicate(pos, arg)),
            _ => Ok(()),
        }
    }

    fn starts_formals(&mut self) -> Result<bool> {
        Ok(match self.peek_at(1)?.1 {
            Token::Ellipsis => true,
            Token::Char(b'}') => matches!(self.peek_at(2)?.1, Token::Char(b':' | b'@')),
            Token::Id(_) => match self.peek_at(2)?.1 {
                Token::Char(b',' | b'?') => true,
                Token::Char(b'}') => matches!(self.peek_at(3)?.1, Token::Char(b':' | b'@')),
                _ => false,
            },
            _ => false,
        })
    }

    fn formals(&mut self) -> Result<Formals> {
        self.expect(&Token::Char(b'{'))?;
        let mut formals = Vec::new();
        let mut ellipsis = false;
        while !self.eat(&Token::Char(b'}'))? {
            if self.eat(&Token::Ellipsis)? {
                ellipsis = true;
                self.expect(&Token::Char(b'}'))?;
                break;
            }
            let pos = self.pos()?;
            let name = self.identifier()?;
            let default = if self.eat(&Token::Char(b'?'))? {
                Some(self.expr()?)
            } else {
                None
            };
            formals.push(Formal { pos, name, default });
            if !self.eat(&Token::Char(b','))? {
                self.expect(&Token::Char(b'}'))?;
                break;
            }
        }
        Ok(Formals { formals, ellipsis })
    }

    fn identifier(&mut self) -> Result<Symbol> {
        if let Token::Id(name) = *self.peek()? {
            self.advance()?;
            Ok(self.symbols.intern(name))
        } else {
            self.unexpected()
        }
    }

    fn pipes(&mut self) -> Result<Expr> {
        let mut left = self.operators(0)?;
        if *self.peek()? == Token::PipeFrom {
            let (pos, _) = self.advance()?;
            let right = self.pipe_from()?;
            return Ok(call(pos, left, right));
        }
        while *self.peek()? == Token::PipeInto {
            let (pos, _) = self.advance()?;
            let right = self.operators(0)?;
            left = call(pos, right, left);
        }
        Ok(left)
    }

    fn pipe_from(&mut self) -> Result<Expr> {
        let left = self.operators(0)?;
        if *self.peek()? != Token::PipeFrom {
            return Ok(left);
        }
        let (pos, _) = self.advance()?;
        let right = self.pipe_from()?;
        Ok(call(pos, left, right))
    }

    fn operators(&mut self, min: u8) -> Result<Expr> {
        let start = self.pos()?;
        let mut left = if self.eat(&Token::Char(b'!'))? {
            Expr::Not(Box::new(self.operators(NOT)?))
        } else if self.eat(&Token::Char(b'-'))? {
            let operand = self.operators(NEGATE)?;
            Self::arithmetic(start, self.known.sub, Expr::Int(0), operand)
        } else {
            self.application()?
        };
        let mut previous = None;
        while let Some((level, assoc, op)) = infix(self.peek()?) {
            if level < min {
                break;
            }
            if previous == Some(level) && assoc == Assoc::None {
                return self.unexpected();
            }
            previous = Some(level);
            let (pos, _) = self.advance()?;
            if matches!(op, Infix::HasAttr) {
                left = Expr::HasAttr(Box::new(left), self.attr_path()?);
                continue;
            }
            let right_pos = self.pos()?;
            let right = self.operators(if assoc == Assoc::Right {
                level
            } else {
                level + 1
            })?;
            left = self.infix(op, pos, (start, left), (right_pos, right));
        }
        Ok(left)
    }

    fn infix(
        &self,
        op: Infix,
        pos: Pos,
        (left_pos, left): (Pos, Expr),
        (right_pos, right): (Pos, Expr),
    ) -> Expr {
        let known = self.known;
        match op {
            Infix::Binary(op) => Expr::Binary(pos, op, Box::new(left), Box::new(right)),
            Infix::Less => Self::arithmetic(pos, known.less_than, left, right),
            Infix::Greater => Self::arithmetic(pos, known.less_than, right, left),
            Infix::LessEq => Expr::Not(Box::new(Self::arithmetic(
                pos,
                known.less_than,
                right,
                left,
            ))),
            Infix::GreaterEq => Expr::Not(Box::new(Self::arithmetic(
                pos,
                known.less_than,
                left,
                right,
            ))),
            Infix::Sub => Self::arithmetic(pos, known.sub, left, right),
            Infix::Mul => Self::arithmetic(pos, known.mul, left, right),
            Infix::Div => Self::arithmetic(pos, known.div, left, right),
            Infix::Add | Infix::HasAttr => Expr::Concat {
                pos,
                force_string: false,
                parts: vec![(left_pos, left), (right_pos, right)],
            },
        }
    }

    fn arithmetic(pos: Pos, fun: Symbol, left: Expr, right: Expr) -> Expr {
        Expr::Call {
            pos,
            fun: Box::new(Expr::Var(pos, fun)),
            args: vec![left, right],
        }
    }

    fn application(&mut self) -> Result<Expr> {
        let pos = self.pos()?;
        let mut fun = self.select()?;
        while starts_simple(self.peek()?) {
            let arg = self.select()?;
            fun = call(pos, fun, arg);
        }
        Ok(fun)
    }

    fn select(&mut self) -> Result<Expr> {
        let pos = self.pos()?;
        let base = self.simple()?;
        if self.eat(&Token::Char(b'.'))? {
            let path = self.attr_path()?;
            let default = if self.eat(&Token::Or)? {
                Some(Box::new(self.select()?))
            } else {
                None
            };
            return Ok(Expr::Select {
                pos,
                base: Box::new(base),
                path,
                default,
            });
        }
        if self.eat(&Token::Or)? {
            return Ok(Expr::Call {
                pos,
                fun: Box::new(base),
                args: vec![Expr::Var(pos, self.known.or)],
            });
        }
        Ok(base)
    }

    fn simple(&mut self) -> Result<Expr> {
        if !starts_simple(self.peek()?) {
            return self.unexpected();
        }
        let (pos, token) = self.advance()?;
        Ok(match token {
            Token::Id(b"__curPos") => Expr::CurPos(pos),
            Token::Id(name) => Expr::Var(pos, self.symbols.intern(name)),
            Token::Int(int) => Expr::Int(int),
            Token::Float(float) => Expr::Float(float),
            Token::Quote => self.string(pos)?,
            Token::IndentOpen => self.indented_string(pos)?,
            Token::Path(text) => {
                let path = path::join(self.options.base, text);
                self.path(pos, path, text)?
            }
            Token::HomePath(text) => {
                let Some(home) = self.options.home else {
                    return Err(Error::parse(
                        pos,
                        format!(
                            "the path '{}' can not be resolved in pure mode",
                            String::from_utf8_lossy(text)
                        ),
                    ));
                };
                let path = path::join(home, text.get(2..).unwrap_or_default());
                self.path(pos, path, text)?
            }
            Token::SearchPath(text) => {
                let name = text.get(1..text.len() - 1).unwrap_or_default().to_vec();
                Expr::Call {
                    pos,
                    fun: Box::new(Expr::Var(pos, self.known.find_file)),
                    args: vec![Expr::Var(pos, self.known.nix_path), Expr::Str(name)],
                }
            }
            Token::Uri(text) => Expr::Str(text.to_vec()),
            Token::Let => {
                self.expect(&Token::Char(b'{'))?;
                let mut attrs = self.bindings(&Token::Char(b'}'))?;
                attrs.recursive = true;
                attrs.pos = pos;
                Expr::Select {
                    pos,
                    base: Box::new(Expr::Attrs(Box::new(attrs))),
                    path: vec![AttrName::Static(self.known.body)],
                    default: None,
                }
            }
            Token::Rec => {
                self.expect(&Token::Char(b'{'))?;
                let mut attrs = self.bindings(&Token::Char(b'}'))?;
                attrs.recursive = true;
                attrs.pos = pos;
                Expr::Attrs(Box::new(attrs))
            }
            Token::Char(b'{') => {
                let mut attrs = self.bindings(&Token::Char(b'}'))?;
                attrs.pos = pos;
                Expr::Attrs(Box::new(attrs))
            }
            Token::Char(b'(') => {
                let expr = self.expr()?;
                self.expect(&Token::Char(b')'))?;
                expr
            }
            _ => {
                let mut items = Vec::new();
                while !self.eat(&Token::Char(b']'))? {
                    items.push(self.select()?);
                }
                Expr::List(items)
            }
        })
    }

    fn path(&mut self, pos: Pos, mut path: Vec<u8>, text: &[u8]) -> Result<Expr> {
        if text.len() > 1 && text.last() == Some(&b'/') && path.last() != Some(&b'/') {
            path.push(b'/');
        }
        let first = Expr::Path(path);
        if self.eat(&Token::PathEnd)? {
            return Ok(first);
        }
        let mut parts = vec![(pos, first)];
        while !self.eat(&Token::PathEnd)? {
            parts.push(self.string_part()?);
        }
        Ok(Expr::Concat {
            pos,
            force_string: false,
            parts,
        })
    }

    fn string_part(&mut self) -> Result<(Pos, Expr)> {
        match self.advance()? {
            (pos, Token::Str(text)) => Ok((pos, Expr::Str(text))),
            (pos, Token::DollarCurly) => {
                let expr = self.expr()?;
                self.expect(&Token::Char(b'}'))?;
                Ok((pos, expr))
            }
            (pos, token) => Err(Error::parse(
                pos,
                format!("syntax error, unexpected {}", describe(&token)),
            )),
        }
    }

    fn string(&mut self, pos: Pos) -> Result<Expr> {
        let mut parts = Vec::new();
        if matches!(self.peek()?, Token::Str(_)) {
            let (pos, text) = self.string_part()?;
            if self.eat(&Token::Quote)? {
                return Ok(text);
            }
            parts.push((pos, text));
        }
        while !self.eat(&Token::Quote)? {
            parts.push(self.string_part()?);
        }
        if parts.is_empty() {
            return Ok(Expr::Str(Vec::new()));
        }
        Ok(Expr::Concat {
            pos,
            force_string: true,
            parts,
        })
    }

    fn indented_string(&mut self, pos: Pos) -> Result<Expr> {
        let mut parts = Vec::new();
        loop {
            match self.advance()? {
                (_, Token::IndentClose) => break,
                (pos, Token::IndentStr { text, indented }) => {
                    parts.push((pos, Part::Text { text, indented }));
                }
                (pos, Token::DollarCurly) => {
                    let expr = self.expr()?;
                    self.expect(&Token::Char(b'}'))?;
                    parts.push((pos, Part::Expr(expr)));
                }
                (pos, token) => {
                    return Err(Error::parse(
                        pos,
                        format!("syntax error, unexpected {}", describe(&token)),
                    ));
                }
            }
        }
        Ok(indent::strip(pos, parts))
    }

    fn attr_name(&mut self) -> Result<AttrName> {
        let (pos, token) = self.advance()?;
        let expr = match token {
            Token::Id(name) => return Ok(AttrName::Static(self.symbols.intern(name))),
            Token::Or => return Ok(AttrName::Static(self.known.or)),
            Token::Quote => self.string(pos)?,
            Token::DollarCurly => {
                let expr = self.expr()?;
                self.expect(&Token::Char(b'}'))?;
                expr
            }
            token => {
                return Err(Error::parse(
                    pos,
                    format!("syntax error, unexpected {}", describe(&token)),
                ));
            }
        };
        Ok(if let Expr::Str(name) = expr {
            AttrName::Static(self.symbols.intern(&name))
        } else {
            AttrName::Dynamic(expr)
        })
    }

    fn attr_path(&mut self) -> Result<Vec<AttrName>> {
        let mut path = vec![self.attr_name()?];
        while self.eat(&Token::Char(b'.'))? {
            path.push(self.attr_name()?);
        }
        Ok(path)
    }

    fn bindings(&mut self, end: &Token<'_>) -> Result<Attrs> {
        let mut attrs = Attrs::default();
        while !self.eat(end)? {
            if self.eat(&Token::Inherit)? {
                self.inherit(&mut attrs)?;
            } else {
                let pos = self.pos()?;
                let path = self.attr_path()?;
                self.expect(&Token::Char(b'='))?;
                let value = self.expr()?;
                self.expect(&Token::Char(b';'))?;
                self.add_path(&mut attrs, path, pos, value)?;
            }
        }
        Ok(attrs)
    }

    fn inherit(&mut self, attrs: &mut Attrs) -> Result<()> {
        let from = if self.eat(&Token::Char(b'('))? {
            let from = self.expr()?;
            self.expect(&Token::Char(b')'))?;
            attrs.inherit_from.push(from);
            Some(attrs.inherit_from.len() - 1)
        } else {
            None
        };
        while !self.eat(&Token::Char(b';'))? {
            let pos = self.pos()?;
            let AttrName::Static(name) = self.attr_name()? else {
                return Err(Error::parse(
                    pos,
                    "dynamic attributes not allowed in inherit",
                ));
            };
            if let Some(previous) = attrs.attrs.get(&name) {
                return Err(self.duplicate(&[name], pos, previous.pos));
            }
            let (kind, value) = match from {
                None => (AttrKind::Inherited, Expr::Var(pos, name)),
                Some(index) => (
                    AttrKind::InheritedFrom,
                    Expr::Select {
                        pos,
                        base: Box::new(Expr::InheritFrom(index)),
                        path: vec![AttrName::Static(name)],
                        default: None,
                    },
                ),
            };
            attrs.attrs.insert(name, AttrDef { pos, kind, value });
        }
        Ok(())
    }

    fn add_path(
        &self,
        attrs: &mut Attrs,
        path: Vec<AttrName>,
        pos: Pos,
        value: Expr,
    ) -> Result<()> {
        let mut attrs = attrs;
        let mut taken = Vec::new();
        let mut path = path.into_iter().peekable();
        while let Some(name) = path.next() {
            let last = path.peek().is_none();
            attrs = match name {
                AttrName::Static(name) => {
                    if last {
                        let def = AttrDef {
                            pos,
                            kind: AttrKind::Plain,
                            value,
                        };
                        return self.add(attrs, &mut taken, name, def);
                    }
                    taken.push(name);
                    let nested = attrs.attrs.entry(name).or_insert_with(|| AttrDef {
                        pos,
                        kind: AttrKind::Plain,
                        value: Expr::Attrs(Box::default()),
                    });
                    let previous = nested.pos;
                    let Expr::Attrs(nested) = &mut nested.value else {
                        return Err(self.duplicate(&taken, pos, previous));
                    };
                    nested
                }
                AttrName::Dynamic(name) => {
                    if last {
                        attrs.dynamic.push(DynamicAttr { pos, name, value });
                        return Ok(());
                    }
                    attrs.dynamic.push(DynamicAttr {
                        pos,
                        name,
                        value: Expr::Attrs(Box::default()),
                    });
                    let Some(DynamicAttr {
                        value: Expr::Attrs(nested),
                        ..
                    }) = attrs.dynamic.last_mut()
                    else {
                        return Ok(());
                    };
                    nested
                }
            };
        }
        Ok(())
    }

    fn add(
        &self,
        attrs: &mut Attrs,
        taken: &mut Vec<Symbol>,
        name: Symbol,
        def: AttrDef,
    ) -> Result<()> {
        let existing = match attrs.attrs.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(def);
                return Ok(());
            }
            Entry::Occupied(entry) => entry.into_mut(),
        };
        taken.push(name);
        let (Expr::Attrs(into), Expr::Attrs(from)) = (&mut existing.value, def.value) else {
            return Err(self.duplicate(taken, def.pos, existing.pos));
        };
        let offset = into.inherit_from.len();
        let from = *from;
        for (name, mut def) in from.attrs {
            if def.kind == AttrKind::InheritedFrom
                && let Expr::Select { base, .. } = &mut def.value
                && let Expr::InheritFrom(index) = &mut **base
            {
                *index += offset;
            }
            self.add(into, taken, name, def)?;
        }
        into.dynamic.extend(from.dynamic);
        into.inherit_from.extend(from.inherit_from);
        taken.pop();
        Ok(())
    }

    fn duplicate(&self, path: &[Symbol], pos: Pos, previous: Pos) -> Box<Error> {
        let path: Vec<_> = path.iter().map(|name| self.symbols.show(*name)).collect();
        let name = path.join(".");
        let at = self
            .sources
            .locate(previous)
            .map(|location| format!(" at {location}"))
            .unwrap_or_default();
        Error::parse(pos, format!("attribute '{name}' already defined{at}"))
    }
}

fn describe(token: &Token<'_>) -> String {
    let text = match token {
        Token::Eof => return "end of file".to_owned(),
        Token::Id(_) => return "identifier".to_owned(),
        Token::Int(_) => return "integer".to_owned(),
        Token::Float(_) => return "floating-point literal".to_owned(),
        Token::Str(_) | Token::Quote => return "'\"'".to_owned(),
        Token::IndentOpen | Token::IndentClose | Token::IndentStr { .. } => {
            return "start of an indented string".to_owned();
        }
        Token::Path(_) => return "path".to_owned(),
        Token::HomePath(_) | Token::PathEnd | Token::SearchPath(_) => return "path".to_owned(),
        Token::Uri(_) => return "URI".to_owned(),
        Token::Char(c) => return format!("'{}'", char::from(*c).escape_default()),
        Token::If => "if",
        Token::Then => "then",
        Token::Else => "else",
        Token::Assert => "assert",
        Token::With => "with",
        Token::Let => "let",
        Token::In => "in",
        Token::Rec => "rec",
        Token::Inherit => "inherit",
        Token::Or => "or",
        Token::Ellipsis => "...",
        Token::Eq => "==",
        Token::NotEq => "!=",
        Token::LessEq => "<=",
        Token::GreaterEq => ">=",
        Token::And => "&&",
        Token::OrOr => "||",
        Token::Implies => "->",
        Token::Update => "//",
        Token::Concat => "++",
        Token::PipeFrom => "<|",
        Token::PipeInto => "|>",
        Token::DollarCurly => "${",
    };
    format!("'{text}'")
}
