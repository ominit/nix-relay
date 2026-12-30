use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    os::unix::ffi::OsStrExt,
    path::Path,
    rc::Rc,
};

use nix_relay_store::{
    content::{Method, fixed_output_path},
    drv::{Derivation, InputOutputs, Masked, Output, output_placeholder, placeholder},
    hash::{Algorithm, Digest},
};

use crate::{
    attrs::{Attr, Attrs},
    error::{Context as _, Error, Result},
    eval::{Coerce, Contexts, Eval},
    json,
    pos::Pos,
    value::{Context, Single, Slot, Value},
};

#[derive(Default)]
pub struct Derivations<'a> {
    created: RefCell<HashMap<&'a [u8], Rc<Derivation>>>,
    masked: RefCell<HashMap<String, Masked>>,
}

#[derive(Default)]
struct Draft<'a> {
    drv: Derivation,
    json: Option<BTreeMap<&'a [u8], Vec<u8>>>,
    contexts: Contexts<'a>,
    outputs: Vec<String>,
    content_addressed: bool,
    impure: bool,
    hash: Option<String>,
    algorithm: Option<Algorithm>,
    method: Option<Method>,
}

fn utf8(text: &[u8], pos: Pos) -> Result<String> {
    String::from_utf8(text.to_vec()).map_err(|error| {
        Error::eval(
            pos,
            format!(
                "'{}' is not valid UTF-8: {error}",
                String::from_utf8_lossy(text)
            ),
        )
    })
}

fn failed(pos: Pos) -> impl Fn(color_eyre::Report) -> Box<Error> {
    move |error| Error::eval(pos, format!("{error:#}"))
}

impl<'a> Derivations<'a> {
    pub fn created(&self, path: &[u8]) -> Option<Rc<Derivation>> {
        self.created.borrow().get(path).cloned()
    }

    pub fn paths(&self) -> Vec<&'a [u8]> {
        let mut paths: Vec<_> = self.created.borrow().keys().copied().collect();
        paths.sort_unstable();
        paths
    }

    fn read(&self, path: &str) -> color_eyre::Result<Rc<Derivation>> {
        if let Some(drv) = self.created(path.as_bytes()) {
            return Ok(drv);
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()));
        Ok(Rc::new(Derivation::parse(&std::fs::read(path)?)?))
    }

    fn masked(&self, path: &str) -> color_eyre::Result<Masked> {
        if let Some(masked) = self.masked.borrow().get(path) {
            return Ok(masked.clone());
        }
        let masked = self.read(path)?.masked(|input| self.masked(input))?;
        self.masked
            .borrow_mut()
            .insert(path.to_owned(), masked.clone());
        Ok(masked)
    }

    fn closure(&self, path: &str) -> color_eyre::Result<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        let mut pending = vec![path.to_owned()];
        while let Some(path) = pending.pop() {
            if !found.insert(path.clone()) || !path.ends_with(".drv") {
                continue;
            }
            let drv = self.read(&path)?;
            pending.extend(drv.input_drvs.keys().cloned());
            pending.extend(drv.input_srcs.iter().cloned());
        }
        Ok(found)
    }
}

impl<'a> Eval<'a> {
    pub fn derivation_strict(&self, attrs: &'a Attrs<'a>, pos: Pos) -> Result<Value<'a>> {
        let name = attrs.get(self.known.name).ok_or_else(|| {
            Error::eval(pos, "attribute 'name' missing").traced(
                pos,
                "in the attrset passed as argument to builtins.derivationStrict",
            )
        })?;
        let name = self
            .force_at(name.value, name.pos)
            .and_then(|value| {
                self.expect_plain_str(
                    value,
                    name.pos,
                    "while evaluating the `name` attribute passed to builtins.derivationStrict",
                )
            })
            .trace(name.pos, || {
                "while evaluating the derivation attribute 'name'".to_owned()
            })?;
        let name = utf8(name, pos)?;
        self.instantiate(&name, attrs, pos).trace(Pos::NONE, || {
            format!("while evaluating derivation '{name}'")
        })
    }

    fn flag(&self, attrs: &Attrs<'a>, name: crate::symbol::Symbol, pos: Pos) -> Result<bool> {
        let Some(slot) = attrs.value(name) else {
            return Ok(false);
        };
        let value = self.force_at(slot, pos)?;
        self.expect_bool(
            value,
            pos,
            &format!(
                "while evaluating the `{}` attribute passed to builtins.derivationStrict",
                self.symbols.show(name)
            ),
        )
    }

    fn instantiate(&self, name: &str, attrs: &'a Attrs<'a>, pos: Pos) -> Result<Value<'a>> {
        check_name(name, pos)?;
        let structured = self.flag(attrs, self.known.structured_attrs, pos)?;
        let ignore_nulls = self.flag(attrs, self.known.ignore_nulls, pos)?;
        let mut draft = Draft {
            json: structured.then(BTreeMap::new),
            outputs: vec!["out".to_owned()],
            ..Draft::default()
        };
        for attr in self.sorted(attrs) {
            if attr.name == self.known.ignore_nulls {
                continue;
            }
            self.attribute(&mut draft, attr, ignore_nulls, pos)
                .trace(attr.pos, || {
                    format!(
                        "while evaluating attribute '{}' of derivation '{name}'",
                        self.symbols.show(attr.name)
                    )
                })?;
        }
        if let Some(entries) = draft.json.take() {
            let mut out = vec![b'{'];
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                json::quote(&mut out, key, pos)?;
                out.push(b':');
                out.extend(value);
            }
            out.push(b'}');
            draft.drv.env.insert(b"__json".to_vec(), out);
        }
        self.add_inputs(&mut draft, pos)?;
        if draft.drv.builder.is_empty() {
            return Err(Error::eval(pos, "required attribute 'builder' missing"));
        }
        if draft.drv.system.is_empty() {
            return Err(Error::eval(pos, "required attribute 'system' missing"));
        }
        self.add_outputs(&mut draft, name, pos)?;
        self.finish(draft.drv, name, pos)
    }

    fn attribute(
        &self,
        draft: &mut Draft<'a>,
        attr: &'a Attr<'a>,
        ignore_nulls: bool,
        pos: Pos,
    ) -> Result<()> {
        let known = self.known;
        if ignore_nulls && matches!(self.force_at(attr.value, pos)?, Value::Null) {
            return Ok(());
        }
        if attr.name == known.content_addressed || attr.name == known.impure {
            let value = self.force_at(attr.value, pos)?;
            let set = self.expect_bool(value, pos, "")?;
            if attr.name == known.impure {
                draft.impure = set;
            } else {
                draft.content_addressed = set;
            }
            return Ok(());
        }
        if attr.name == known.args {
            let value = self.force_at(attr.value, pos)?;
            for arg in self.expect_list(value, pos, "")? {
                let arg = self.coerce_slot(
                    *arg,
                    Coerce::ENVIRONMENT,
                    &mut draft.contexts,
                    pos,
                    "while evaluating an element of the argument list",
                )?;
                draft.drv.args.push(arg.to_vec());
            }
            return Ok(());
        }
        if draft.json.is_some() {
            return self.structured_attribute(draft, attr, pos);
        }
        let text = self.coerce_slot(
            attr.value,
            Coerce::ENVIRONMENT,
            &mut draft.contexts,
            pos,
            "",
        )?;
        draft
            .drv
            .env
            .insert(self.symbols.name(attr.name).to_vec(), text.to_vec());
        if attr.name == known.outputs {
            let outputs = text
                .split(u8::is_ascii_whitespace)
                .filter(|output| !output.is_empty())
                .map(|output| utf8(output, pos))
                .collect::<Result<_>>()?;
            return set_outputs(draft, outputs, pos);
        }
        self.special_attribute(draft, attr, text, pos)
    }

    fn special_attribute(
        &self,
        draft: &mut Draft<'a>,
        attr: &Attr<'a>,
        text: &[u8],
        pos: Pos,
    ) -> Result<()> {
        let known = self.known;
        if attr.name == known.builder {
            draft.drv.builder = text.to_vec();
        } else if attr.name == known.system {
            draft.drv.system = utf8(text, pos)?;
        } else if attr.name == known.output_hash {
            draft.hash = Some(utf8(text, pos)?);
        } else if attr.name == known.output_hash_algo {
            draft.algorithm = Algorithm::parse(&utf8(text, pos)?);
        } else if attr.name == known.output_hash_mode {
            let mode = utf8(text, pos)?;
            draft.method = Some(Method::parse(&mode).ok_or_else(|| {
                Error::eval(
                    pos,
                    format!("invalid value '{mode}' for 'outputHashMode' attribute"),
                )
            })?);
        }
        Ok(())
    }

    fn structured_attribute(
        &self,
        draft: &mut Draft<'a>,
        attr: &'a Attr<'a>,
        pos: Pos,
    ) -> Result<()> {
        let known = self.known;
        if attr.name == known.structured_attrs {
            return Ok(());
        }
        let value = self.force_at(attr.value, pos)?;
        let mut json = Vec::new();
        self.write_json(&mut json, value, &mut draft.contexts, pos, true)?;
        if let Some(entries) = &mut draft.json {
            entries.insert(self.symbols.name(attr.name), json);
        }
        if attr.name == known.outputs {
            let mut outputs = Vec::new();
            for output in self.expect_list(value, pos, "")? {
                let output = self.force_at(*output, pos)?;
                outputs.push(utf8(self.expect_plain_str(output, pos, "")?, pos)?);
            }
            return set_outputs(draft, outputs, pos);
        }
        if attr.name == known.builder {
            let builder = self.expect_str(value, pos, "")?;
            draft.contexts.extend_from_slice(builder.context);
            draft.drv.builder = builder.text.to_vec();
            return Ok(());
        }
        if [
            known.system,
            known.output_hash,
            known.output_hash_algo,
            known.output_hash_mode,
        ]
        .contains(&attr.name)
        {
            let text = self.expect_plain_str(value, pos, "")?;
            return self.special_attribute(draft, attr, text, pos);
        }
        Ok(())
    }

    fn add_inputs(&self, draft: &mut Draft<'a>, pos: Pos) -> Result<()> {
        let mut seen = HashSet::new();
        for context in std::mem::take(&mut draft.contexts) {
            if !seen.insert(context) {
                continue;
            }
            match context {
                Context::Path(path) => {
                    draft.drv.input_srcs.insert(utf8(path, pos)?);
                }
                Context::Output(drv, output) => {
                    let wanted = input(&mut draft.drv.input_drvs, drv, pos)?;
                    wanted.outputs.insert(utf8(output, pos)?);
                }
                Context::DrvClosure(path) => {
                    let paths = self
                        .derivations
                        .closure(&utf8(path, pos)?)
                        .map_err(failed(pos))?;
                    for path in paths {
                        if path.ends_with(".drv") {
                            let drv = self.derivations.read(&path).map_err(failed(pos))?;
                            draft
                                .drv
                                .input_drvs
                                .entry(path.clone())
                                .or_default()
                                .outputs
                                .extend(drv.outputs.keys().cloned());
                        }
                        draft.drv.input_srcs.insert(path);
                    }
                }
            }
        }
        Ok(())
    }

    fn add_outputs(&self, draft: &mut Draft<'a>, name: &str, pos: Pos) -> Result<()> {
        let only_out = matches!(draft.outputs.as_slice(), [output] if output == "out");
        if name.ends_with(".drv") && !(draft.method == Some(Method::Text) && only_out) {
            return Err(Error::eval(
                pos,
                "derivation names are allowed to end in '.drv' only if they produce a single derivation file",
            ));
        }
        let drv = &mut draft.drv;
        if let Some(hash) = &draft.hash {
            if !only_out {
                return Err(Error::eval(
                    pos,
                    "multiple outputs are not supported in fixed-output derivations",
                ));
            }
            let digest = if hash.is_empty() {
                let algorithm = draft.algorithm.ok_or_else(|| {
                    Error::eval(pos, "empty hash requires explicit hash algorithm")
                })?;
                let digest = Digest {
                    algorithm,
                    bytes: vec![0; algorithm.size()],
                };
                self.log(&format!(
                    "warning: found empty hash, assuming '{}'",
                    digest.sri()
                ));
                digest
            } else {
                Digest::parse(hash, draft.algorithm).map_err(failed(pos))?
            };
            let method = draft.method.unwrap_or(Method::Flat);
            let path =
                fixed_output_path(name, method, &digest, &BTreeSet::new()).map_err(failed(pos))?;
            drv.env.insert(b"out".to_vec(), path.clone().into_bytes());
            drv.outputs.insert(
                "out".to_owned(),
                Output {
                    path,
                    hash_algo: method.with_algorithm(digest.algorithm),
                    hash: digest.base16(),
                },
            );
            return Ok(());
        }
        if draft.content_addressed || draft.impure {
            if draft.content_addressed && draft.impure {
                return Err(Error::eval(
                    pos,
                    "derivation cannot be both content-addressed and impure",
                ));
            }
            let method = draft.method.unwrap_or(Method::NixArchive);
            let hash_algo = method.with_algorithm(draft.algorithm.unwrap_or(Algorithm::Sha256));
            for output in &draft.outputs {
                drv.env.insert(
                    output.clone().into_bytes(),
                    placeholder(output).into_bytes(),
                );
                drv.outputs.insert(
                    output.clone(),
                    Output {
                        path: String::new(),
                        hash_algo: hash_algo.clone(),
                        hash: if draft.impure { "impure" } else { "" }.to_owned(),
                    },
                );
            }
            return Ok(());
        }
        for output in &draft.outputs {
            drv.env.insert(output.clone().into_bytes(), Vec::new());
            drv.outputs.insert(output.clone(), Output::default());
        }
        drv.fill_in_output_paths(name, |input| self.derivations.masked(input))
            .map_err(failed(pos))
    }

    fn finish(&self, drv: Derivation, name: &str, pos: Pos) -> Result<Value<'a>> {
        let references = drv
            .input_drvs
            .keys()
            .chain(&drv.input_srcs)
            .cloned()
            .collect();
        let path = self.store.add_text(
            self,
            &format!("{name}.drv"),
            &drv.contents(),
            &references,
            pos,
        )?;
        let shown = utf8(path, pos)?;
        if !self.derivations.masked.borrow().contains_key(&shown) {
            let masked = drv
                .masked(|input| self.derivations.masked(input))
                .map_err(failed(pos))?;
            self.derivations
                .masked
                .borrow_mut()
                .insert(shown.clone(), masked);
        }
        let single = &*self.arena.alloc(Single::Path(path));
        let mut result = vec![(
            self.known.drv_path,
            Slot::Ready(self.wrap_str(path, self.arena.alloc([Context::DrvClosure(path)]))),
        )];
        for (output, value) in &drv.outputs {
            let text = if value.path.is_empty() {
                output_placeholder(&shown, &[output]).map_err(failed(pos))?
            } else {
                value.path.clone()
            };
            let context = Context::Output(single, self.arena.alloc_slice_copy(output.as_bytes()));
            result.push((
                self.symbols.intern(output.as_bytes()),
                self.alloc_str_with(text.as_bytes(), self.arena.alloc([context]))
                    .into(),
            ));
        }
        self.derivations
            .created
            .borrow_mut()
            .insert(path, Rc::new(drv));
        Ok(self.attrs_of(result))
    }

    pub fn output_of(&self, drv: &'a Single<'a>, output: &'a [u8], pos: Pos) -> Result<Value<'a>> {
        let mut outputs = vec![utf8(output, pos)?];
        let mut inner = drv;
        let path = loop {
            match inner {
                Single::Path(path) => break utf8(path, pos)?,
                Single::Output(drv, output) => {
                    outputs.push(utf8(output, pos)?);
                    inner = drv;
                }
            }
        };
        outputs.reverse();
        let context = self.arena.alloc([Context::Output(drv, output)]);
        let known = match outputs.as_slice() {
            [output] => self
                .derivations
                .read(&path)
                .ok()
                .and_then(|drv| drv.outputs.get(output).map(|output| output.path.clone()))
                .filter(|path| !path.is_empty()),
            _ => None,
        };
        let text = match known {
            Some(path) => path,
            None => {
                let outputs: Vec<_> = outputs.iter().map(String::as_str).collect();
                output_placeholder(&path, &outputs).map_err(failed(pos))?
            }
        };
        Ok(self.alloc_str_with(text.as_bytes(), context))
    }
}

fn input<'d>(
    inputs: &'d mut BTreeMap<String, InputOutputs>,
    drv: &Single<'_>,
    pos: Pos,
) -> Result<&'d mut InputOutputs> {
    match drv {
        Single::Path(path) => Ok(inputs.entry(utf8(path, pos)?).or_default()),
        Single::Output(drv, output) => Ok(input(inputs, drv, pos)?
            .dynamic
            .entry(utf8(output, pos)?)
            .or_default()),
    }
}

fn set_outputs(draft: &mut Draft<'_>, outputs: Vec<String>, pos: Pos) -> Result<()> {
    let mut seen = HashSet::new();
    for output in &outputs {
        if !seen.insert(output) {
            return Err(Error::eval(
                pos,
                format!("duplicate derivation output '{output}'"),
            ));
        }
        if output == "drvPath" {
            return Err(Error::eval(pos, "invalid derivation output name 'drvPath'"));
        }
    }
    if outputs.is_empty() {
        return Err(Error::eval(
            pos,
            "derivation cannot have an empty set of outputs",
        ));
    }
    draft.outputs = outputs;
    Ok(())
}

pub fn check_name(name: &str, pos: Pos) -> Result<()> {
    const MAX: usize = 211;
    let problem = if name.is_empty() {
        "name must not be empty".to_owned()
    } else if name.len() > MAX {
        format!("name '{name}' must be no longer than {MAX} characters")
    } else if matches!(name.split('-').next(), Some("." | "..")) {
        format!("name '{name}' is not valid")
    } else if let Some(c) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || "+-._?=".contains(*c)))
    {
        format!("name '{name}' contains illegal character '{c}'")
    } else {
        return Ok(());
    };
    Err(Error::eval(
        pos,
        format!("invalid derivation name: {problem}. Please pass a different 'name'."),
    ))
}
