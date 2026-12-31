use memchr::{memchr2, memchr3, memmem};

use crate::{
    error::{Error, Result},
    pos::{Pos, Source},
};

#[derive(Debug, Clone, PartialEq)]
pub enum Token<'t> {
    Eof,
    If,
    Then,
    Else,
    Assert,
    With,
    Let,
    In,
    Rec,
    Inherit,
    Or,
    Ellipsis,
    Eq,
    NotEq,
    LessEq,
    GreaterEq,
    And,
    OrOr,
    Implies,
    Update,
    Concat,
    PipeFrom,
    PipeInto,
    Id(&'t [u8]),
    Int(i64),
    Float(f64),
    DollarCurly,
    Quote,
    Str(Vec<u8>),
    IndentOpen,
    IndentClose,
    IndentStr { text: Vec<u8>, indented: bool },
    Path(&'t [u8]),
    HomePath(&'t [u8]),
    PathEnd,
    SearchPath(&'t [u8]),
    Uri(&'t [u8]),
    Char(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    Str,
    IndentStr,
    PathStart,
    InPath,
    InPathSlash,
}

pub struct Lexer<'t> {
    source: Source<'t>,
    offset: usize,
    modes: Vec<Mode>,
    pipe_operators: bool,
}

fn is_id_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\'' | b'-')
}

fn is_path(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+')
}

fn is_uri_scheme(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')
}

fn is_uri(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"%/?:@&=+$,-_.!~*'".contains(&c)
}

fn run(text: &[u8], accept: impl Fn(u8) -> bool) -> usize {
    text.iter().position(|c| !accept(*c)).unwrap_or(text.len())
}

fn digits(text: &[u8]) -> usize {
    run(text, |c| c.is_ascii_digit())
}

fn after(text: &[u8], len: usize) -> &[u8] {
    text.get(len..).unwrap_or_default()
}

fn segments(text: &[u8]) -> usize {
    let mut len = 0;
    while after(text, len).first() == Some(&b'/') {
        let segment = run(after(text, len + 1), is_path);
        if segment == 0 {
            break;
        }
        len += 1 + segment;
    }
    len
}

fn path_len(text: &[u8]) -> usize {
    let start = run(text, is_path);
    match segments(after(text, start)) {
        0 => 0,
        len => trailing_slash(text, start + len),
    }
}

fn home_path_len(text: &[u8]) -> usize {
    if text.first() != Some(&b'~') {
        return 0;
    }
    match segments(after(text, 1)) {
        0 => 0,
        len => trailing_slash(text, 1 + len),
    }
}

fn trailing_slash(text: &[u8], len: usize) -> usize {
    len + usize::from(after(text, len).first() == Some(&b'/'))
}

fn path_segment_len(text: &[u8]) -> usize {
    let start = run(text, is_path);
    if after(text, start).first() == Some(&b'/') {
        start + 1
    } else {
        0
    }
}

fn starts_interpolated_path(text: &[u8]) -> bool {
    let segment = path_segment_len(text);
    (segment > 0 && after(text, segment).starts_with(b"${")) || text.starts_with(b"~/${")
}

fn search_path_len(text: &[u8]) -> usize {
    if text.first() != Some(&b'<') {
        return 0;
    }
    let start = run(after(text, 1), is_path);
    if start == 0 {
        return 0;
    }
    let len = 1 + start + segments(after(text, 1 + start));
    if after(text, len).first() == Some(&b'>') {
        len + 1
    } else {
        0
    }
}

fn uri_len(text: &[u8]) -> usize {
    if !text.first().is_some_and(u8::is_ascii_alphabetic) {
        return 0;
    }
    let scheme = run(text, is_uri_scheme);
    if after(text, scheme).first() != Some(&b':') {
        return 0;
    }
    match run(after(text, scheme + 1), is_uri) {
        0 => 0,
        len => scheme + 1 + len,
    }
}

fn float_len(text: &[u8]) -> usize {
    let whole = digits(text);
    let starts_nonzero = text.first().is_some_and(|c| (b'1'..=b'9').contains(c));
    if after(text, whole).first() != Some(&b'.') {
        return 0;
    }
    let fraction = digits(after(text, whole + 1));
    let zero_or_nothing = whole == 0 || (whole == 1 && text.first() == Some(&b'0'));
    if !(starts_nonzero || (zero_or_nothing && fraction > 0)) {
        return 0;
    }
    let len = whole + 1 + fraction;
    let exponent = after(text, len);
    if !matches!(exponent.first(), Some(b'e' | b'E')) {
        return len;
    }
    let sign = usize::from(matches!(exponent.get(1), Some(b'+' | b'-')));
    match digits(after(exponent, 1 + sign)) {
        0 => len,
        power => len + 1 + sign + power,
    }
}

fn block_comment_len(text: &[u8]) -> Option<usize> {
    let end = memmem::find(after(text, 2), b"*/")?;
    Some(2 + end + 2)
}

fn unescape(text: &[u8]) -> Vec<u8> {
    if memchr2(b'\\', b'\r', text).is_none() {
        return text.to_vec();
    }
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter().copied().peekable();
    while let Some(c) = bytes.next() {
        match c {
            b'\\' => match bytes.next() {
                Some(b'n') => out.push(b'\n'),
                Some(b'r') => out.push(b'\r'),
                Some(b't') => out.push(b'\t'),
                Some(c) => out.push(c),
                None => {}
            },
            b'\r' => {
                out.push(b'\n');
                bytes.next_if_eq(&b'\n');
            }
            c => out.push(c),
        }
    }
    out
}

impl<'t> Lexer<'t> {
    pub fn new(source: Source<'t>, pipe_operators: bool) -> Self {
        Self {
            source,
            offset: 0,
            modes: vec![Mode::Default],
            pipe_operators,
        }
    }

    fn rest(&self) -> &'t [u8] {
        after(self.source.text, self.offset)
    }

    fn here(&self) -> Pos {
        self.source.pos(self.offset)
    }

    fn take(&mut self, len: usize) -> &'t [u8] {
        let text = self.rest();
        let len = len.min(text.len());
        self.offset += len;
        text.get(..len).unwrap_or_default()
    }

    fn replace_mode(&mut self, mode: Mode) {
        self.modes.pop();
        self.modes.push(mode);
    }

    pub fn next(&mut self) -> Result<(Pos, Token<'t>)> {
        match self.modes.last().copied().unwrap_or(Mode::Default) {
            Mode::Default => self.default(),
            Mode::Str => self.string(),
            Mode::IndentStr => self.indented_string(),
            Mode::PathStart => {
                let pos = self.here();
                self.replace_mode(Mode::InPathSlash);
                if self.rest().starts_with(b"~/") {
                    Ok((pos, Token::HomePath(self.take(2))))
                } else {
                    let len = path_segment_len(self.rest());
                    Ok((pos, Token::Path(self.take(len))))
                }
            }
            mode @ (Mode::InPath | Mode::InPathSlash) => self.in_path(mode),
        }
    }

    fn skip_blank(&mut self) {
        loop {
            let text = self.rest();
            let len = match text {
                [b' ' | b'\t' | b'\r' | b'\n', ..] => {
                    run(text, |c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
                }
                [b'#', ..] => memchr2(b'\r', b'\n', text).unwrap_or(text.len()),
                [b'/', b'*', ..] => match block_comment_len(text) {
                    Some(len) => len,
                    None => return,
                },
                _ => return,
            };
            self.offset += len;
        }
    }

    fn default(&mut self) -> Result<(Pos, Token<'t>)> {
        self.skip_blank();
        let pos = self.here();
        let text = self.rest();
        let Some(&first) = text.first() else {
            return Ok((pos, Token::Eof));
        };

        if is_id_start(first) {
            let len = run(text, is_id);
            if !matches!(text.get(len), Some(b'.' | b'+' | b'/' | b':')) {
                return Ok((pos, keyword(self.take(len))));
            }
        }
        if is_path(first) || matches!(first, b'/' | b'~' | b'<') {
            if starts_interpolated_path(text) {
                self.modes.push(Mode::PathStart);
                return self.next();
            }
            let id = if is_id_start(first) {
                run(text, is_id)
            } else {
                0
            };
            let int = digits(text);
            let float = float_len(text);
            let path = path_len(text);
            let home = home_path_len(text);
            let search = search_path_len(text);
            let uri = uri_len(text);
            let longest = [id, int, float, path, home, search, uri]
                .into_iter()
                .max()
                .unwrap_or_default();
            if longest > 0 {
                let token = self.take(longest);
                return Ok((
                    pos,
                    if longest == id {
                        keyword(token)
                    } else if longest == int {
                        Token::Int(
                            parse_number(token).ok_or_else(|| invalid(pos, "integer", token))?,
                        )
                    } else if longest == float {
                        Token::Float(
                            parse_number(token)
                                .filter(|float: &f64| {
                                    float.is_normal()
                                        || (*float == 0.0
                                            && token
                                                .iter()
                                                .take_while(|&&byte| !matches!(byte, b'e' | b'E'))
                                                .all(|byte| matches!(byte, b'.' | b'0')))
                                })
                                .ok_or_else(|| invalid(pos, "float", token))?,
                        )
                    } else if longest == path || longest == home {
                        self.modes.push(if token.last() == Some(&b'/') {
                            Mode::InPathSlash
                        } else {
                            Mode::InPath
                        });
                        if longest == path {
                            Token::Path(token)
                        } else {
                            Token::HomePath(token)
                        }
                    } else if longest == search {
                        Token::SearchPath(token)
                    } else {
                        Token::Uri(token)
                    },
                ));
            }
        }
        self.operator(pos, first)
    }

    fn operator(&mut self, pos: Pos, first: u8) -> Result<(Pos, Token<'t>)> {
        let text = self.rest();
        let (len, token) = match text {
            [b'.', b'.', b'.', ..] => (3, Token::Ellipsis),
            [b'=', b'=', ..] => (2, Token::Eq),
            [b'!', b'=', ..] => (2, Token::NotEq),
            [b'<', b'=', ..] => (2, Token::LessEq),
            [b'>', b'=', ..] => (2, Token::GreaterEq),
            [b'&', b'&', ..] => (2, Token::And),
            [b'|', b'|', ..] => (2, Token::OrOr),
            [b'-', b'>', ..] => (2, Token::Implies),
            [b'/', b'/', ..] => (2, Token::Update),
            [b'+', b'+', ..] => (2, Token::Concat),
            [b'<', b'|', ..] => (2, Token::PipeFrom),
            [b'|', b'>', ..] => (2, Token::PipeInto),
            [b'$', b'{', ..] => {
                self.modes.push(Mode::Default);
                (2, Token::DollarCurly)
            }
            [b'{', ..] => {
                self.modes.push(Mode::Default);
                (1, Token::Char(b'{'))
            }
            [b'}', ..] => {
                if self.modes.len() > 1 {
                    self.modes.pop();
                }
                (1, Token::Char(b'}'))
            }
            [b'"', ..] => {
                self.modes.push(Mode::Str);
                (1, Token::Quote)
            }
            [b'\'', b'\'', rest @ ..] => {
                self.modes.push(Mode::IndentStr);
                let spaces = run(rest, |c| c == b' ');
                let blank = if rest.get(spaces) == Some(&b'\n') {
                    spaces + 1
                } else {
                    0
                };
                (2 + blank, Token::IndentOpen)
            }
            _ => (1, Token::Char(first)),
        };
        if matches!(token, Token::PipeFrom | Token::PipeInto) && !self.pipe_operators {
            return Err(Error::parse(
                pos,
                "experimental Nix feature 'pipe-operators' is disabled; add '--extra-experimental-features pipe-operators' to enable it",
            ));
        }
        self.offset += len;
        Ok((pos, token))
    }

    fn string(&mut self) -> Result<(Pos, Token<'t>)> {
        let pos = self.here();
        let text = self.rest();
        let mut len = 0;
        loop {
            len += match after(text, len) {
                [b'$', b'\\', _, ..] => 3,
                [b'$', b'"', ..] => 1,
                [b'$', b'{' | b'\\', ..] | [b'"' | b'$' | b'\\'] | [b'"', ..] | [] => break,
                [b'$' | b'\\', _, ..] => 2,
                rest => memchr3(b'$', b'"', b'\\', rest).unwrap_or(rest.len()),
            };
        }
        if len > 0 {
            let token = unescape(self.take(len));
            if token.contains(&0) {
                return Err(null_byte(pos, &token));
            }
            return Ok((pos, Token::Str(token)));
        }
        Ok((
            pos,
            match text {
                [b'"', ..] => {
                    self.take(1);
                    self.modes.pop();
                    Token::Quote
                }
                [b'$', b'{', ..] => {
                    self.take(2);
                    self.modes.push(Mode::Default);
                    Token::DollarCurly
                }
                _ => Token::Eof,
            },
        ))
    }

    fn indented_string(&mut self) -> Result<(Pos, Token<'t>)> {
        let pos = self.here();
        let text = self.rest();
        let mut len = 0;
        loop {
            len += match after(text, len) {
                [b'$', b'{' | b'\'', ..] | [b'\'', b'\'' | b'$', ..] | [b'$' | b'\''] | [] => break,
                [b'$' | b'\'', _, ..] => 2,
                rest => memchr2(b'$', b'\'', rest).unwrap_or(rest.len()),
            };
        }
        if len > 0 {
            let token = self.take(len).to_vec();
            if token.contains(&0) {
                return Err(null_byte(pos, &token));
            }
            return Ok((
                pos,
                Token::IndentStr {
                    text: token,
                    indented: true,
                },
            ));
        }
        let literal = |text: &[u8]| Token::IndentStr {
            text: text.to_vec(),
            indented: false,
        };
        let (len, token) = match text {
            [b'\'', b'\'', b'$', ..] => (3, literal(b"$")),
            [b'\'', b'\'', b'\'', ..] => (3, literal(b"''")),
            [b'\'', b'\'', b'\\', _, ..] => {
                let escaped = unescape(text.get(2..4).unwrap_or_default());
                if escaped.contains(&0) {
                    return Err(null_byte(pos, &escaped));
                }
                (4, literal(&escaped))
            }
            [b'$', b'{', ..] => {
                self.modes.push(Mode::Default);
                (2, Token::DollarCurly)
            }
            [b'\'', b'\'', ..] => {
                self.modes.pop();
                (2, Token::IndentClose)
            }
            [b'\'', ..] => (1, literal(b"'")),
            [b'$', ..] => (1, literal(b"$")),
            _ => (0, Token::Eof),
        };
        self.offset += len;
        Ok((pos, token))
    }

    fn in_path(&mut self, mode: Mode) -> Result<(Pos, Token<'t>)> {
        let pos = self.here();
        let text = self.rest();
        if text.starts_with(b"${") {
            self.take(2);
            self.replace_mode(Mode::InPath);
            self.modes.push(Mode::Default);
            return Ok((pos, Token::DollarCurly));
        }
        let len = path_len(text)
            .max(path_segment_len(text))
            .max(run(text, is_path));
        if len > 0 {
            let token = self.take(len);
            self.replace_mode(if token.last() == Some(&b'/') {
                Mode::InPathSlash
            } else {
                Mode::InPath
            });
            return Ok((pos, Token::Str(token.to_vec())));
        }
        if mode == Mode::InPathSlash {
            return Err(Error::parse(pos, "path has a trailing slash"));
        }
        self.modes.pop();
        Ok((pos, Token::PathEnd))
    }
}

fn parse_number<T: std::str::FromStr>(text: &[u8]) -> Option<T> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

fn invalid(pos: Pos, what: &str, text: &[u8]) -> Box<Error> {
    Error::parse(
        pos,
        format!("invalid {what} '{}'", String::from_utf8_lossy(text)),
    )
}

fn null_byte(pos: Pos, text: &[u8]) -> Box<Error> {
    let shown = String::from_utf8_lossy(text).replace('\0', "␀");
    Error::parse(
        pos,
        format!(
            "input string '{shown}' cannot be represented as Nix string because it contains null bytes"
        ),
    )
}

fn keyword(text: &[u8]) -> Token<'_> {
    match text {
        b"if" => Token::If,
        b"then" => Token::Then,
        b"else" => Token::Else,
        b"assert" => Token::Assert,
        b"with" => Token::With,
        b"let" => Token::Let,
        b"in" => Token::In,
        b"rec" => Token::Rec,
        b"inherit" => Token::Inherit,
        b"or" => Token::Or,
        _ => Token::Id(text),
    }
}
