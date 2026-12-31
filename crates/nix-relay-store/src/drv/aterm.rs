use std::collections::BTreeMap;

use super::{Derivation, InputOutputs, Output, Result, bail, eyre};

const MAX_NESTING: usize = 32;

pub fn parse(input: &[u8]) -> Result<Derivation> {
    let mut p = Parser {
        input,
        pos: 0,
        nesting: 0,
    };
    if !p.eat(b"Derive(") && !p.eat(b"DrvWithVersion(\"xp-dyn-drv\",") {
        bail!("unsupported derivation format");
    }
    let outputs = p.list(|p| {
        p.expect(b"(")?;
        let name = p.string()?;
        p.expect(b",")?;
        let path = p.string()?;
        p.expect(b",")?;
        let hash_algo = p.string()?;
        p.expect(b",")?;
        let hash = p.string()?;
        p.expect(b")")?;
        Ok((
            name,
            Output {
                path,
                hash_algo,
                hash,
            },
        ))
    })?;
    p.expect(b",")?;
    let input_drvs = p.list(Parser::input)?;
    p.expect(b",")?;
    let input_srcs = p.list(Parser::string)?;
    p.expect(b",")?;
    let system = p.string()?;
    p.expect(b",")?;
    let builder = p.bytes()?;
    p.expect(b",")?;
    let args = p.list(Parser::bytes)?;
    p.expect(b",")?;
    let env = p.list(|p| {
        p.expect(b"(")?;
        let key = p.bytes()?;
        p.expect(b",")?;
        let value = p.bytes()?;
        p.expect(b")")?;
        Ok((key, value))
    })?;
    p.expect(b")")?;
    if p.pos != input.len() {
        bail!("trailing data after derivation at byte {}", p.pos);
    }
    Ok(Derivation {
        outputs: outputs.into_iter().collect(),
        input_drvs: input_drvs.into_iter().collect(),
        input_srcs: input_srcs.into_iter().collect(),
        system,
        builder,
        args,
        env: env.into_iter().collect(),
    })
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    nesting: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn eat(&mut self, token: &[u8]) -> bool {
        let matches = self
            .input
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(token));
        if matches {
            self.pos += token.len();
        }
        matches
    }

    fn expect(&mut self, token: &[u8]) -> Result<()> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(eyre!(
                "expected {:?} at byte {}",
                String::from_utf8_lossy(token),
                self.pos
            ))
        }
    }

    fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        self.expect(b"[")?;
        let mut items = Vec::new();
        if self.eat(b"]") {
            return Ok(items);
        }
        loop {
            items.push(item(self)?);
            if self.eat(b"]") {
                return Ok(items);
            }
            self.expect(b",")?;
        }
    }

    fn input(&mut self) -> Result<(String, InputOutputs)> {
        self.expect(b"(")?;
        let key = self.string()?;
        self.expect(b",")?;
        let outputs = if self.eat(b"(") {
            self.nesting += 1;
            if self.nesting > MAX_NESTING {
                bail!("dynamic inputs are nested more than {MAX_NESTING} deep");
            }
            let outputs = self.list(Self::string)?;
            self.expect(b",")?;
            let dynamic = self.list(Self::input)?;
            self.expect(b")")?;
            self.nesting -= 1;
            InputOutputs {
                outputs: outputs.into_iter().collect(),
                dynamic: dynamic.into_iter().collect(),
            }
        } else {
            InputOutputs {
                outputs: self.list(Self::string)?.into_iter().collect(),
                ..InputOutputs::default()
            }
        };
        self.expect(b")")?;
        Ok((key, outputs))
    }

    fn string(&mut self) -> Result<String> {
        let start = self.pos;
        String::from_utf8(self.bytes()?)
            .map_err(|error| eyre!("string at byte {start} is not UTF-8: {error}"))
    }

    fn bytes(&mut self) -> Result<Vec<u8>> {
        self.expect(b"\"")?;
        let mut bytes = Vec::new();
        loop {
            let rest = self.input.get(self.pos..).unwrap_or_default();
            let text = rest.get(..plain(rest)).unwrap_or_default();
            bytes.extend_from_slice(text);
            self.pos += text.len();
            let byte = self
                .peek()
                .ok_or_else(|| eyre!("unterminated string at byte {}", self.pos))?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(bytes),
                b'\\' => {
                    let escaped = self
                        .peek()
                        .ok_or_else(|| eyre!("unterminated escape at byte {}", self.pos))?;
                    self.pos += 1;
                    bytes.push(match escaped {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        other => other,
                    });
                }
                other => bytes.push(other),
            }
        }
    }
}

pub fn unparse(drv: &Derivation, inputs: &BTreeMap<String, InputOutputs>) -> Vec<u8> {
    let mut w = Vec::with_capacity(4096);
    if inputs.values().any(|wanted| !wanted.dynamic.is_empty()) {
        w.extend_from_slice(b"DrvWithVersion(\"xp-dyn-drv\",");
    } else {
        w.extend_from_slice(b"Derive(");
    }
    list(&mut w, &drv.outputs, |w, (name, output)| {
        tuple(
            w,
            &[
                name.as_bytes(),
                output.path.as_bytes(),
                output.hash_algo.as_bytes(),
                output.hash.as_bytes(),
            ],
        );
    });
    w.push(b',');
    list(&mut w, inputs, input);
    w.push(b',');
    list(&mut w, &drv.input_srcs, |w, src| string(w, src.as_bytes()));
    w.push(b',');
    string(&mut w, drv.system.as_bytes());
    w.push(b',');
    string(&mut w, &drv.builder);
    w.push(b',');
    list(&mut w, &drv.args, |w, arg| string(w, arg));
    w.push(b',');
    list(&mut w, &drv.env, |w, (key, value)| tuple(w, &[key, value]));
    w.push(b')');
    w
}

fn input(w: &mut Vec<u8>, (key, wanted): (&String, &InputOutputs)) {
    w.push(b'(');
    string(w, key.as_bytes());
    w.push(b',');
    let outputs = |w: &mut Vec<u8>| {
        list(w, &wanted.outputs, |w, output| string(w, output.as_bytes()));
    };
    if wanted.dynamic.is_empty() {
        outputs(w);
    } else {
        w.push(b'(');
        outputs(w);
        w.push(b',');
        list(w, &wanted.dynamic, input);
        w.push(b')');
    }
    w.push(b')');
}

fn list<T>(
    w: &mut Vec<u8>,
    items: impl IntoIterator<Item = T>,
    mut item: impl FnMut(&mut Vec<u8>, T),
) {
    w.push(b'[');
    for (index, value) in items.into_iter().enumerate() {
        if index > 0 {
            w.push(b',');
        }
        item(w, value);
    }
    w.push(b']');
}

fn tuple(w: &mut Vec<u8>, fields: &[&[u8]]) {
    w.push(b'(');
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            w.push(b',');
        }
        string(w, field);
    }
    w.push(b')');
}

fn plain(text: &[u8]) -> usize {
    const BLOCK: usize = 32;
    let special = |byte: &u8| {
        u8::from(*byte == b'"')
            | u8::from(*byte == b'\\')
            | u8::from(*byte == b'\n')
            | u8::from(*byte == b'\r')
            | u8::from(*byte == b'\t')
    };
    let (blocks, _) = text.as_chunks::<BLOCK>();
    let clean = blocks
        .iter()
        .take_while(|block| block.iter().fold(0, |found, byte| found | special(byte)) == 0)
        .count()
        * BLOCK;
    let rest = text.get(clean..).unwrap_or_default();
    clean
        + rest
            .iter()
            .position(|byte| special(byte) != 0)
            .unwrap_or(rest.len())
}

fn string(w: &mut Vec<u8>, value: &[u8]) {
    w.push(b'"');
    let mut rest = value;
    loop {
        let (text, special) = rest.split_at_checked(plain(rest)).unwrap_or_default();
        w.extend_from_slice(text);
        let Some((byte, after)) = special.split_first() else {
            break;
        };
        w.extend_from_slice(&[
            b'\\',
            match byte {
                b'\n' => b'n',
                b'\r' => b'r',
                b'\t' => b't',
                other => *other,
            },
        ]);
        rest = after;
    }
    w.push(b'"');
}
