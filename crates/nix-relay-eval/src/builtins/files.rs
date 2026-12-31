use std::{collections::BTreeSet, os::unix::ffi::OsStrExt};

use nix_relay_store::{
    content::store_hash,
    hash::{Algorithm, Digest, NIX32},
};
use rustc_hash::FxHashMap;

use super::{Args, prims};
use crate::{
    error::{Error, Kind, Result},
    eval::{Coerce, Contexts, Eval},
    path,
    store::{Request, os, store_root},
    value::{Context, Value},
};

prims! {
    "path" / 1 => add_path,
    "filterSource" / 2 => filter_source,
    "toFile" / 2 => to_file,
    "readFile" / 1 => read_file,
    "readFileType" / 1 => read_file_type,
    "readDir" / 1 => read_dir,
    "pathExists" / 1 => path_exists,
    "findFile" / 2 => find_file,
    "storePath" / 1 => store_path,
    "toPath" / 1 => to_path,
}

fn stored<'a>(eval: &Eval<'a>, path: &'a [u8]) -> Value<'a> {
    eval.wrap_str(path, eval.arena.alloc_slice_copy(&[Context::Path(path)]))
}

fn add_source<'a>(
    args: &Args<'_, 'a>,
    mut source: Request<'a>,
    contexts: Contexts<'a>,
) -> Result<Value<'a>> {
    let eval = args.eval;
    source.file = eval.store.realise(eval, &contexts, source.file, args.pos)?;
    if !contexts.is_empty() {
        source.references = eval.store.references(&source.file);
    }
    let path = eval.store.add_source(eval, source, args.pos)?;
    Ok(stored(eval, path))
}

fn add_path<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let attrs = args.attrs(0, "while evaluating the argument passed to 'builtins.path'")?;
    let mut source = Request::default();
    let mut contexts = Vec::new();
    for attr in eval.all(attrs) {
        let name = eval.symbols.name(attr.name);
        let doing = format!(
            "while evaluating the '{}' attribute passed to 'builtins.path'",
            String::from_utf8_lossy(name)
        );
        let force = || eval.force_at(attr.value, attr.pos);
        match name {
            b"path" => {
                source.file = eval.coerce_to_path(attr.value, &mut contexts, attr.pos, &doing)?
            }
            b"name" => source.name = eval.expect_plain_str(force()?, attr.pos, &doing)?.to_vec(),
            b"filter" => source.filter = Some(eval.expect_function(force()?, attr.pos, &doing)?),
            b"recursive" => source.recursive = eval.expect_bool(force()?, attr.pos, &doing)?,
            b"sha256" => {
                let hash = eval.expect_plain_str(force()?, attr.pos, &doing)?;
                let digest = Digest::parse_allow_empty(
                    &String::from_utf8_lossy(hash),
                    Some(Algorithm::Sha256),
                )
                .map_err(|error| Error::eval(attr.pos, error.to_string()))?;
                if hash.is_empty() {
                    eval.log(&format!(
                        "warning: found empty hash, assuming '{}'",
                        digest.sri()
                    ));
                }
                source.expected = Some(digest);
            }
            _ => {
                return Err(Error::eval(
                    attr.pos,
                    format!(
                        "unsupported argument '{}' to 'builtins.path'",
                        String::from_utf8_lossy(name)
                    ),
                ));
            }
        }
    }
    if source.file.is_empty() {
        return Err(Error::eval(
            args.pos,
            "missing required 'path' attribute in the first argument to 'builtins.path'",
        ));
    }
    add_source(args, source, contexts)
}

fn filter_source<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let mut contexts = Vec::new();
    let file = args.eval.coerce_to_path(
        args.slot(1),
        &mut contexts,
        args.pos,
        "while evaluating the second argument passed to 'builtins.filterSource'",
    )?;
    let filter = args.function(
        0,
        "while evaluating the first argument passed to builtins.filterSource",
    )?;
    add_source(
        args,
        Request {
            file,
            filter: Some(filter),
            ..Request::default()
        },
        contexts,
    )
}

fn to_file<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let name = args.plain_str(
        0,
        "while evaluating the first argument passed to builtins.toFile",
    )?;
    let name =
        std::str::from_utf8(name).map_err(|error| Error::eval(args.pos, error.to_string()))?;
    let contents = args.str(
        1,
        "while evaluating the second argument passed to builtins.toFile",
    )?;
    let mut references = BTreeSet::new();
    for context in contents.context {
        let Context::Path(path) = context else {
            return Err(Error::eval(
                args.pos,
                format!(
                    "files created by builtins.toFile may not reference derivations, but {name} references {}",
                    String::from_utf8_lossy(&context.encode())
                ),
            ));
        };
        references.insert(String::from_utf8_lossy(path).into_owned());
    }
    let eval = args.eval;
    let path = eval
        .store
        .add_text(eval, name, contents.text, &references, args.pos)?;
    Ok(stored(eval, path))
}

fn read_file<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let file = eval.import_path(args.slot(0), args.pos)?;
    let (resolved, contents) = eval.store.read_resolved(eval, &file, args.pos)?;
    if contents.contains(&0) {
        return Err(Error::eval(
            args.pos,
            format!(
                "the contents of the file '{}' cannot be represented as a Nix string",
                String::from_utf8_lossy(&resolved)
            ),
        ));
    }
    let mut contexts = Vec::new();
    if store_root(&resolved).is_some() {
        let mut candidates = contents
            .split(|byte| !NIX32.contains(byte))
            .flat_map(|word| word.windows(32))
            .peekable();
        if candidates.peek().is_some() {
            let refs = eval.store.references(&resolved);
            let mut by_hash: FxHashMap<_, _> = refs
                .iter()
                .filter_map(|path| Some((store_hash(path.as_bytes())?, path)))
                .collect();
            for hash in candidates {
                if let Some(reference) = by_hash.remove(hash) {
                    contexts.push(Context::Path(
                        eval.arena.alloc_slice_copy(reference.as_bytes()),
                    ));
                }
                if by_hash.is_empty() {
                    break;
                }
            }
        }
    }
    Ok(eval.alloc_str_with(&contents, eval.alloc_contexts(contexts)))
}

fn read_file_type<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let path = eval.import_path(args.slot(0), args.pos)?;
    Ok(eval.alloc_str(eval.store.file_type(eval, &path, args.pos)?))
}

fn read_dir<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let path = eval.import_path(args.slot(0), args.pos)?;
    let entries = eval.store.read_dir(eval, &path, args.pos)?;
    Ok(eval.attrs_of(
        entries
            .into_iter()
            .map(|(name, kind)| (eval.symbols.intern(&name), eval.alloc_str(kind).into())),
    ))
}

fn path_exists<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let value = args.value(0)?;
    let directory =
        matches!(value, Value::Str(s) if s.text.ends_with(b"/") || s.text.ends_with(b"/."));
    let path = eval.import_path(value.into(), args.pos)?;
    Ok(Value::Bool(
        eval.store
            .find(eval, &path, directory, false, args.pos)?
            .is_some(),
    ))
}

fn find_file<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let pos = args.pos;
    let mut entries = Vec::new();
    for &slot in args.list(
        0,
        "while evaluating the first argument passed to builtins.findFile",
    )? {
        let attrs = eval.expect_attrs(
            eval.force_at(slot, pos)?,
            pos,
            "while evaluating an element of the list passed to builtins.findFile",
        )?;
        let prefix = if let Some(prefix) = attrs.value(eval.known.prefix) {
            eval.expect_plain_str(
                eval.force_at(prefix, pos)?,
                pos,
                "while evaluating the 'prefix' attribute passed to builtins.findFile",
            )?
        } else {
            b""
        };
        let path = attrs.value(eval.known.path).ok_or_else(|| {
            Error::eval(
                pos,
                "attribute 'path' missing in an element of the __nixPath",
            )
        })?;
        let mut contexts = Vec::new();
        let path = eval.coerce_slot(
            path,
            Coerce::PLAIN,
            &mut contexts,
            pos,
            "while evaluating the 'path' attribute passed to builtins.findFile",
        )?;
        let path = eval.store.realise(eval, &contexts, path.to_vec(), pos)?;
        entries.push((prefix, path));
    }
    let name = args.plain_str(
        1,
        "while evaluating the second argument passed to builtins.findFile",
    )?;
    for (prefix, base) in entries {
        let Some(suffix) = name.strip_prefix(prefix) else {
            continue;
        };
        if !prefix.is_empty() && !suffix.is_empty() && !suffix.starts_with(b"/") {
            continue;
        }
        let base =
            std::path::absolute(os(&base)).map_err(|error| Error::eval(pos, error.to_string()))?;
        let suffix = path::canonical(suffix);
        let file = path::canonical(&[base.as_os_str().as_bytes(), &suffix].concat());
        if let Some(file) = eval.store.find(eval, &file, false, true, pos)? {
            return Ok(eval.alloc_path(&file));
        }
    }
    if name.starts_with(b"nix/") {
        return Ok(eval.alloc_path(&[b"<", name, b">"].concat()));
    }
    let name = String::from_utf8_lossy(name);
    let message = if eval.settings.pure {
        format!("cannot look up '<{name}>' in pure evaluation mode (use '--impure' to override)")
    } else {
        format!("file '{name}' was not found in the Nix search path (add it using $NIX_PATH or -I)")
    };
    Err(Error::new(Kind::Throw, pos, message))
}

fn store_path<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let pos = args.pos;
    if eval.settings.pure {
        return Err(Error::eval(
            pos,
            "'builtins.storePath' is not allowed in pure evaluation mode",
        ));
    }
    let mut contexts = Vec::new();
    let mut file = eval.coerce_to_path(
        args.slot(0),
        &mut contexts,
        pos,
        "while evaluating the first argument passed to 'builtins.storePath'",
    )?;
    file = eval.store.realise(eval, &contexts, file, pos)?;
    if store_root(&file) != Some(file.as_slice()) {
        let mut ancestor = file.as_slice();
        while ancestor != b"/" {
            if let Some(resolved) = eval.store.find(eval, ancestor, false, true, pos)? {
                let suffix = file.strip_prefix(ancestor).unwrap_or_default();
                file = path::canonical(&[resolved.as_slice(), suffix].concat());
                break;
            }
            ancestor = path::parent(ancestor);
        }
    }
    let Some(root) = store_root(&file).filter(|root| store_hash(root).is_some()) else {
        return Err(Error::eval(
            pos,
            format!(
                "path '{}' is not in the Nix store",
                String::from_utf8_lossy(&file)
            ),
        ));
    };
    if !eval.store.present(root) {
        return Err(eval.missing(root, pos));
    }
    contexts.push(Context::Path(eval.arena.alloc_slice_copy(root)));
    Ok(eval.alloc_str_with(&file, eval.alloc_contexts(contexts)))
}

fn to_path<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let eval = args.eval;
    let mut contexts = Vec::new();
    let file = eval.coerce_to_path(
        args.slot(0),
        &mut contexts,
        args.pos,
        "while evaluating the first argument passed to builtins.toPath",
    )?;
    Ok(eval.alloc_str_with(path::external(&file), eval.alloc_contexts(contexts)))
}
