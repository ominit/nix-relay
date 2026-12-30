use super::ast::Expr;
use crate::pos::Pos;

pub enum Part {
    Text { text: Vec<u8>, indented: bool },
    Expr(Expr),
}

pub fn strip(pos: Pos, parts: Vec<(Pos, Part)>) -> Expr {
    let indent = smallest_indent(&parts);
    let mut line_start = true;
    let mut dropped = 0;
    let mut remaining = parts.len();
    let mut stripped = Vec::new();
    for (pos, part) in parts {
        match part {
            Part::Expr(expr) => {
                line_start = false;
                dropped = 0;
                stripped.push((pos, expr));
            }
            Part::Text { text, .. } => {
                let mut out = Vec::with_capacity(text.len());
                for c in text {
                    if line_start {
                        match c {
                            b' ' => {
                                dropped += 1;
                                if dropped <= indent {
                                    continue;
                                }
                            }
                            b'\n' => dropped = 0,
                            _ => {
                                line_start = false;
                                dropped = 0;
                            }
                        }
                    } else if c == b'\n' {
                        line_start = true;
                    }
                    out.push(c);
                }
                if remaining == 1
                    && let Some(newline) = out.iter().rposition(|c| *c == b'\n')
                    && out.iter().skip(newline + 1).all(|c| *c == b' ')
                {
                    out.truncate(newline + 1);
                }
                if !out.is_empty() {
                    stripped.push((pos, Expr::Str(out)));
                }
            }
        }
        remaining -= 1;
    }

    match stripped.pop() {
        None => Expr::Str(Vec::new()),
        Some((_, Expr::Str(text))) if stripped.is_empty() => Expr::Str(text),
        Some(last) => {
            stripped.push(last);
            Expr::Concat {
                pos,
                force_string: true,
                parts: stripped,
            }
        }
    }
}

fn smallest_indent(parts: &[(Pos, Part)]) -> usize {
    let mut smallest = usize::MAX;
    let mut current = 0;
    let mut line_start = true;
    for (_, part) in parts {
        let Part::Text {
            text,
            indented: true,
        } = part
        else {
            if line_start {
                line_start = false;
                smallest = smallest.min(current);
            }
            continue;
        };
        for c in text {
            match (line_start, c) {
                (true, b' ') => current += 1,
                (_, b'\n') => {
                    line_start = true;
                    current = 0;
                }
                (true, _) => {
                    line_start = false;
                    smallest = smallest.min(current);
                }
                (false, _) => {}
            }
        }
    }
    smallest
}
