use rustc_hash::FxHashSet;

use super::{Args, prims};
use crate::{
    attrs::Attrs,
    error::Result,
    eval::{Contexts, Eval},
    ir::Lambda,
    pos::{Origin, Pos},
    print::general,
    value::Value,
};

prims! {
    "toXML" / 1 => to_xml,
}

fn to_xml<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut contexts = Vec::new();
    let xml = args.eval.print_xml(args.value(0)?, &mut contexts, false)?;
    Ok(args
        .eval
        .alloc_str_with(&xml, args.eval.alloc_contexts(contexts)))
}

impl<'a> Eval<'a> {
    pub fn print_xml(
        &self,
        value: Value<'a>,
        contexts: &mut Contexts<'a>,
        location: bool,
    ) -> Result<Vec<u8>> {
        let mut xml = Xml {
            eval: self,
            out: b"<?xml version='1.0' encoding='utf-8'?>\n".to_vec(),
            depth: 0,
            seen: FxHashSet::default(),
            contexts,
            location,
        };
        xml.open(b"expr", &[]);
        xml.value(value, Pos::NONE)?;
        xml.close(b"expr");
        Ok(xml.out)
    }
}

struct Xml<'e, 'a> {
    eval: &'e Eval<'a>,
    out: Vec<u8>,
    depth: usize,
    seen: FxHashSet<&'a [u8]>,
    contexts: &'e mut Contexts<'a>,
    location: bool,
}

type Field<'a> = (&'static [u8], &'a [u8]);

impl<'a> Xml<'_, 'a> {
    fn tag(&mut self, tag: &[u8], fields: &[Field<'_>]) {
        self.out.resize(self.out.len() + self.depth * 2, b' ');
        self.out.push(b'<');
        self.out.extend_from_slice(tag);
        for (name, value) in fields {
            self.out.push(b' ');
            self.out.extend_from_slice(name);
            self.out.extend_from_slice(b"=\"");
            for &byte in *value {
                match byte {
                    b'<' => self.out.extend_from_slice(b"&lt;"),
                    b'>' => self.out.extend_from_slice(b"&gt;"),
                    b'&' => self.out.extend_from_slice(b"&amp;"),
                    b'"' => self.out.extend_from_slice(b"&quot;"),
                    b'\n' => self.out.extend_from_slice(b"&#xA;"),
                    byte => self.out.push(byte),
                }
            }
            self.out.push(b'"');
        }
    }

    fn open(&mut self, tag: &[u8], fields: &[Field<'_>]) {
        self.tag(tag, fields);
        self.out.extend_from_slice(b">\n");
        self.depth += 1;
    }

    fn located(&mut self, tag: &[u8], name: Option<&[u8]>, pos: Pos) {
        let mut fields: Vec<Field<'_>> = Vec::new();
        let location = self
            .location
            .then(|| self.eval.sources.locate(pos))
            .flatten();
        let (column, line);
        if let Some(location) = location {
            column = location.column.to_string();
            line = location.line.to_string();
            fields.push((b"column", column.as_bytes()));
            fields.push((b"line", line.as_bytes()));
        }
        if let Some(name) = name {
            fields.push((b"name", name));
        }
        if let Some(Origin::File(path)) = location.map(|l| l.origin) {
            fields.push((b"path", path));
        }
        self.open(tag, &fields);
    }

    fn close(&mut self, tag: &[u8]) {
        self.depth -= 1;
        self.tag(b"/", &[]);
        self.out.extend_from_slice(tag);
        self.out.extend_from_slice(b">\n");
    }

    fn leaf(&mut self, tag: &[u8], fields: &[Field<'_>]) {
        self.tag(tag, fields);
        self.out.extend_from_slice(b" />\n");
    }

    fn value(&mut self, value: Value<'a>, pos: Pos) -> Result<()> {
        let _depth = self.eval.enter_call(pos)?;
        match value {
            Value::Null => self.leaf(b"null", &[]),
            Value::Bool(boolean) => self.leaf(
                b"bool",
                &[(b"value", if boolean { b"true" } else { b"false" })],
            ),
            Value::Int(int) => self.leaf(b"int", &[(b"value", int.to_string().as_bytes())]),
            Value::Float(float) => self.leaf(b"float", &[(b"value", general(float).as_bytes())]),
            Value::Str(text) => {
                self.contexts.extend_from_slice(text.context);
                self.leaf(b"string", &[(b"value", text.text)]);
            }
            Value::Path(path) => self.leaf(b"path", &[(b"value", path.0)]),
            Value::Prim(_) => self.leaf(b"unevaluated", &[]),
            Value::Lambda(closure) => self.lambda(closure.lambda),
            Value::Attrs(attrs) => self.attrs(attrs)?,
            Value::List(list) => {
                self.open(b"list", &[]);
                for &item in list.0 {
                    self.value(self.eval.force_at(item, pos)?, pos)?;
                }
                self.close(b"list");
            }
        }
        Ok(())
    }

    fn attrs(&mut self, attrs: &Attrs<'a>) -> Result<()> {
        let eval = self.eval;
        let tag: &[u8] = if eval.is_derivation(attrs)? {
            let mut fields: Vec<Field<'_>> = Vec::new();
            let mut drv_path: &[u8] = &[];
            for (name, symbol) in [
                (b"drvPath", eval.known.drv_path),
                (b"outPath", eval.known.out_path),
            ] {
                if let Some(attr) = attrs.get(symbol)
                    && let Value::Str(text) = eval.force_at(attr.value, attr.pos)?
                {
                    fields.push((name, text.text));
                    if symbol == eval.known.drv_path {
                        drv_path = text.text;
                    }
                }
            }
            self.open(b"derivation", &fields);
            if drv_path.is_empty() || !self.seen.insert(drv_path) {
                self.leaf(b"repeated", &[]);
                self.close(b"derivation");
                return Ok(());
            }
            b"derivation"
        } else {
            self.open(b"attrs", &[]);
            b"attrs"
        };
        for attr in eval.sorted(attrs) {
            self.located(b"attr", Some(eval.symbols.name(attr.name)), attr.pos);
            self.value(eval.force_at(attr.value, attr.pos)?, attr.pos)?;
            self.close(b"attr");
        }
        self.close(tag);
        Ok(())
    }

    fn lambda(&mut self, lambda: &Lambda<'a>) {
        self.located(b"function", None, lambda.pos);
        let name = lambda.arg.map(|arg| self.eval.symbols.name(arg));
        if let Some(formals) = &lambda.formals {
            let mut fields: Vec<Field<'_>> = Vec::new();
            if formals.ellipsis {
                fields.push((b"ellipsis", b"1"));
            }
            if let Some(name) = name {
                fields.push((b"name", name));
            }
            self.open(b"attrspat", &fields);
            let mut names: Vec<_> = formals
                .formals
                .iter()
                .map(|f| self.eval.symbols.name(f.name))
                .collect();
            names.sort_unstable();
            for name in names {
                self.leaf(b"attr", &[(b"name", name)]);
            }
            self.close(b"attrspat");
        } else if let Some(name) = name {
            self.leaf(b"varpat", &[(b"name", name)]);
        }
        self.close(b"function");
    }
}
