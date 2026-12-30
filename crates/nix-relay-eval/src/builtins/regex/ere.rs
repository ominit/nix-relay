use super::engine::{ByteSet, Expr};

pub(super) fn parse(input: &[u8]) -> Option<(Expr, usize)> {
    let mut parser = Parser { input, groups: 0 };
    let expr = parser.expression(0)?;
    parser.input.is_empty().then_some((expr, parser.groups))
}

struct Parser<'a> {
    input: &'a [u8],
    groups: usize,
}

impl Parser<'_> {
    fn take(&mut self) -> Option<u8> {
        let (&first, rest) = self.input.split_first()?;
        self.input = rest;
        Some(first)
    }

    fn eat(&mut self, byte: u8) -> bool {
        if let Some(rest) = self.input.strip_prefix(&[byte]) {
            self.input = rest;
            true
        } else {
            false
        }
    }

    fn expression(&mut self, depth: usize) -> Option<Expr> {
        if depth > 256 {
            return None;
        }
        let mut alternatives = Vec::new();
        loop {
            let mut sequence = Vec::new();
            while !matches!(self.input, [] | [b'|' | b')', ..]) {
                sequence.push(self.term(depth)?);
            }
            alternatives.push(Expr::Sequence(sequence));
            if !self.eat(b'|') {
                return Some(Expr::Alternatives(alternatives));
            }
        }
    }

    fn term(&mut self, depth: usize) -> Option<Expr> {
        let mut term = match self.take()? {
            b'^' => return Some(Expr::Begin),
            b'$' => return Some(Expr::End),
            b'(' => {
                let group = self.groups;
                self.groups += 1;
                let sub = self.expression(depth + 1)?;
                self.eat(b')')
                    .then_some(Expr::Group(group, Box::new(sub)))?
            }
            b'[' => self.bracket()?,
            b'.' => Expr::Byte(ByteSet::all()),
            b'\\' => {
                let c = self.take()?;
                b"^$\\.*+?()[{|"
                    .contains(&c)
                    .then_some(Expr::Byte(ByteSet::single(c)))?
            }
            b'?' | b'+' | b'*' | b'{' => return None,
            c => Expr::Byte(ByteSet::single(c)),
        };
        let mut nesting = depth;
        while matches!(self.input, [b'?' | b'+' | b'*' | b'{', ..]) {
            nesting += 1;
            if nesting > 256 {
                return None;
            }
            let (min, max) = match self.take()? {
                b'?' => (0, Some(1)),
                b'+' => (1, None),
                b'*' => (0, None),
                _ => self.interval()?,
            };
            term = Expr::Repeat(Box::new(term), min, max);
        }
        Some(term)
    }

    fn interval(&mut self) -> Option<(u32, Option<u32>)> {
        let min = self.number()?;
        let max = if self.eat(b',') {
            if self.input.starts_with(b"}") {
                None
            } else {
                Some(self.number()?)
            }
        } else {
            Some(min)
        };
        (self.eat(b'}') && max.is_none_or(|max| max >= min)).then_some((min, max))
    }

    fn number(&mut self) -> Option<u32> {
        let len = self.input.iter().take_while(|c| c.is_ascii_digit()).count();
        let (number, rest) = self.input.split_at_checked(len)?;
        self.input = rest;
        str::from_utf8(number).ok()?.parse().ok()
    }

    fn bracket(&mut self) -> Option<Expr> {
        let negated = self.eat(b'^');
        let mut class = ByteSet::default();
        let mut first = true;
        while first || !self.eat(b']') {
            if !first && matches!(self.input, [b'-', next, ..] if *next != b']') {
                return None;
            }
            first = false;
            let lo = if let [b'[', marker @ (b':' | b'.' | b'='), rest @ ..] = self.input {
                let end = rest.windows(2).position(|w| w == [*marker, b']'])?;
                let name = rest.get(..end)?;
                self.input = rest.get(end + 2..)?;
                if *marker == b':' {
                    named_class(&mut class, name)?;
                    continue;
                }
                let byte = collating_element(name)?;
                if *marker == b'=' {
                    class.add(byte, byte);
                    continue;
                }
                byte
            } else {
                self.take()?
            };
            let hi = if matches!(self.input, [b'-', next, ..] if *next != b']') {
                self.take()?;
                if matches!(self.input, [b'[', b':' | b'.' | b'=', ..]) {
                    return None;
                }
                self.take()?
            } else {
                lo
            };
            if hi < lo {
                return None;
            }
            class.add(lo, hi);
        }
        if negated {
            class.negate();
        }
        Some(Expr::Byte(class))
    }
}

fn named_class(set: &mut ByteSet, name: &[u8]) -> Option<()> {
    let ranges: &[(u8, u8)] = match name.to_ascii_lowercase().as_slice() {
        b"alnum" => &[(b'a', b'z'), (b'A', b'Z'), (b'0', b'9')],
        b"alpha" => &[(b'a', b'z'), (b'A', b'Z')],
        b"blank" => &[(b'\t', b'\t'), (b' ', b' ')],
        b"cntrl" => &[(0, 31), (127, 127)],
        b"digit" | b"d" => &[(b'0', b'9')],
        b"graph" => &[(33, 126)],
        b"lower" => &[(b'a', b'z')],
        b"print" => &[(32, 126)],
        b"punct" => &[(33, 47), (58, 64), (91, 96), (123, 126)],
        b"space" | b"s" => &[(9, 13), (32, 32)],
        b"upper" => &[(b'A', b'Z')],
        b"w" => &[(b'a', b'z'), (b'A', b'Z'), (b'0', b'9'), (b'_', b'_')],
        b"xdigit" => &[(b'0', b'9'), (b'A', b'F'), (b'a', b'f')],
        _ => return None,
    };
    for &(lo, hi) in ranges {
        set.add(lo, hi);
    }
    Some(())
}

fn collating_element(name: &[u8]) -> Option<u8> {
    if let [c] = name
        && c.is_ascii_alphabetic()
    {
        return Some(*c);
    }
    let names = "NUL SOH STX ETX EOT ENQ ACK alert backspace tab newline vertical-tab form-feed carriage-return SO SI DLE DC1 DC2 DC3 DC4 NAK SYN ETB CAN EM SUB ESC IS4 IS3 IS2 IS1 space exclamation-mark quotation-mark number-sign dollar-sign percent-sign ampersand apostrophe left-parenthesis right-parenthesis asterisk plus-sign comma hyphen period slash zero one two three four five six seven eight nine colon semicolon less-than-sign equals-sign greater-than-sign question-mark commercial-at";
    let extra =
        "left-square-bracket backslash right-square-bracket circumflex underscore grave-accent";
    let tail = "left-curly-bracket vertical-line right-curly-bracket tilde DEL";
    for (offset, list) in [(0, names), (91, extra), (123, tail)] {
        if let Some(index) = list.split(' ').position(|s| s.as_bytes() == name) {
            return u8::try_from(offset + index).ok();
        }
    }
    None
}
