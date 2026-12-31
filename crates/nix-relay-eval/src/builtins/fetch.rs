use std::collections::BTreeSet;

use nix_relay_store::{
    content::{Method, fixed_output_path},
    hash::{Algorithm, Digest},
};
use serde_json::Value as Json;

use super::{Args, PrimDef, prims};
use crate::{
    error::{Context as _, Error, Result},
    eval::{Contexts, Question},
    path,
    value::{Context, Prim, Slot, Value},
};

prims! {
    "fetchClosure" / 1 => fetch_closure,
    "fetchGit" / 1 => fetch_git,
    "fetchMercurial" / 1 => fetch_mercurial,
    "fetchTarball" / 1 => fetch_tarball,
    "fetchTree" / 1 => fetch_tree,
    "fetchurl" / 1 => fetch_url,
    "flakeRefToString" / 1 => flake_ref_to_string,
    "parseFlakeRef" / 1 => parse_flake_ref,
}

fn fetch_closure<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    ask_nix(args, "fetchClosure")
}

fn fetch_git<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    ask_nix(args, "fetchGit")
}

fn fetch_mercurial<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    ask_nix(args, "fetchMercurial")
}

fn flake_ref_to_string<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    ask_nix(args, "flakeRefToString")
}

fn parse_flake_ref<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    ask_nix(args, "parseFlakeRef")
}

fn fetch_tarball<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    if let Some(hash) = field(args, b"sha256")? {
        let name = field(args, b"name")?.unwrap_or_else(|| "source".to_owned());
        if let Some(found) = present(args, &name, Method::NixArchive, &hash)? {
            return Ok(found);
        }
    }
    ask_nix(args, "fetchTarball")
}

fn fetch_url<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    if let Some(hash) = field(args, b"sha256")? {
        let name = match (field(args, b"name")?, field(args, b"url")?) {
            (Some(name), _) => name,
            (None, Some(url)) => {
                String::from_utf8_lossy(path::base_name(url.as_bytes())).into_owned()
            }
            (None, None) => String::new(),
        };
        if let Some(found) = present(args, &name, Method::Flat, &hash)? {
            return Ok(found);
        }
    }
    ask_nix(args, "fetchurl")
}

fn field(args: &Args<'_, '_>, name: &[u8]) -> Result<Option<String>> {
    let Value::Attrs(attrs) = args.value(0)? else {
        return Ok(None);
    };
    let Some(slot) = attrs.value(args.eval.symbols.intern(name)) else {
        return Ok(None);
    };
    let value = args.eval.force_at(slot, args.pos)?;
    let text = args
        .eval
        .expect_str(value, args.pos, "while evaluating a fetcher argument")?;
    Ok(Some(String::from_utf8_lossy(text.text).into_owned()))
}

fn present<'a>(
    args: &Args<'_, 'a>,
    name: &str,
    method: Method,
    hash: &str,
) -> Result<Option<Value<'a>>> {
    let failed = |error: color_eyre::Report| Error::eval(args.pos, format!("{error:#}"));
    let digest = Digest::parse(hash, Some(Algorithm::Sha256)).map_err(failed)?;
    let path = fixed_output_path(name, method, &digest, &BTreeSet::new()).map_err(failed)?;
    Ok(args
        .eval
        .store
        .present(path.as_bytes())
        .then(|| store_string(args, path.as_bytes())))
}

fn store_string<'a>(args: &Args<'_, 'a>, path: &[u8]) -> Value<'a> {
    let path = &*args.eval.arena.alloc_slice_copy(path);
    args.eval
        .wrap_str(path, args.eval.arena.alloc([Context::Path(path)]))
}

fn fetch_tree<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    match stored_tree(args)? {
        Some(tree) => Ok(tree),
        None => ask_nix(args, "fetchTree"),
    }
}

fn stored_tree<'a>(args: &Args<'_, 'a>) -> Result<Option<Value<'a>>> {
    const REV: usize = 7;
    let eval = args.eval;
    let Value::Attrs(attrs) = args.value(0)? else {
        return Ok(None);
    };
    if field(args, b"type")?.as_deref() != Some("path") {
        return Ok(None);
    }
    let (Some(source), Some(hash)) = (field(args, b"path")?, field(args, b"narHash")?) else {
        return Ok(None);
    };
    let digest = Digest::parse(&hash, Some(Algorithm::Sha256))
        .map_err(|error| Error::eval(args.pos, format!("{error:#}")))?;
    if !has_no_references(&source, &digest) || !eval.store.present(source.as_bytes()) {
        return Ok(None);
    }
    eval.store
        .known_references(source.as_bytes(), BTreeSet::new());
    let number = |name: &[u8]| -> Result<Option<i64>> {
        let Some(slot) = attrs.value(eval.symbols.intern(name)) else {
            return Ok(None);
        };
        let value = eval.force_at(slot, args.pos)?;
        eval.expect_int(value, args.pos, "while evaluating a fetcher argument")
            .map(Some)
    };
    let modified = number(b"lastModified")?.unwrap_or_default();
    let mut tree: Vec<(&[u8], Slot<'a>)> = vec![
        (b"outPath", store_string(args, source.as_bytes()).into()),
        (b"narHash", eval.alloc_str(digest.sri().as_bytes()).into()),
        (b"lastModified", Value::Int(modified).into()),
        (
            b"lastModifiedDate",
            eval.alloc_str(date(modified).as_bytes()).into(),
        ),
    ];
    if let Some(rev) = field(args, b"rev")? {
        let short = rev.get(..REV).unwrap_or(&rev);
        tree.push((b"shortRev", eval.alloc_str(short.as_bytes()).into()));
        tree.push((b"rev", eval.alloc_str(rev.as_bytes()).into()));
    }
    if let Some(count) = number(b"revCount")? {
        tree.push((b"revCount", Value::Int(count).into()));
    }
    Ok(Some(
        eval.attrs_of(
            tree.into_iter()
                .map(|(name, value)| (eval.symbols.intern(name), value)),
        ),
    ))
}

pub fn date(seconds: i64) -> String {
    const DAY: i64 = 86_400;
    const ERA: i64 = 146_097;
    let time = seconds.rem_euclid(DAY);
    let days = seconds.div_euclid(DAY) + 719_468;
    let era = days.div_euclid(ERA);
    let day_of_era = days.rem_euclid(ERA);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

fn has_no_references(path: &str, digest: &Digest) -> bool {
    fixed_output_path("source", Method::NixArchive, digest, &BTreeSet::new())
        .is_ok_and(|known| known == path)
}

fn is_pinned(argument: &Json) -> bool {
    let text = |name: &str| argument.get(name).and_then(Json::as_str);
    let is_commit = |rev: &str| {
        matches!(rev.len(), 40 | 64) && rev.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    text("type") != Some("indirect")
        && (text("rev").is_some_and(is_commit)
            || ["narHash", "sha256"]
                .iter()
                .any(|hash| text(hash).is_some_and(|hash| !hash.is_empty())))
}

const FETCH: PrimDef = PrimDef {
    name: "fetchTree",
    arity: 1,
    run: |eval, slots, pos| {
        let args = Args { eval, slots, pos };
        let expr = args.plain_str(0, "while fetching a source again")?;
        let answer = answer(&args, &String::from_utf8_lossy(expr), false)?;
        match answer.get("path").and_then(Json::as_str) {
            Some(path) => Ok(store_string(&args, path.as_bytes())),
            None => Err(Error::eval(pos, "Nix did not say where the source is")),
        }
    },
};

fn answer(args: &Args<'_, '_>, expr: &str, pinned: bool) -> Result<serde_json::Map<String, Json>> {
    let shown = (args.eval.settings.ask_nix)(Question { expr, pinned })
        .map_err(|error| Error::eval(args.pos, error))?;
    serde_json::from_str(&shown)
        .map_err(|error| Error::eval(args.pos, format!("reading Nix's answer: {error}")))
}

fn ask_nix<'a>(args: &Args<'_, 'a>, builtin: &str) -> Result<Value<'a>> {
    let eval = args.eval;
    let mut json = Vec::new();
    let mut contexts = Contexts::new();
    eval.write_json(&mut json, args.value(0)?, &mut contexts, args.pos, false)?;
    let json = eval.store.realise(eval, &contexts, json, args.pos)?;
    let pinned = serde_json::from_slice(&json).is_ok_and(|argument| is_pinned(&argument));
    let mut text = Vec::new();
    crate::json::quote(&mut text, &json, args.pos)?;
    let text = String::from_utf8_lossy(&text).replace("${", "\\${");
    let expr = format!(
        "let result = builtins.{builtin} (builtins.fromJSON {text}); in \
         if builtins.isAttrs result && result ? outPath \
         then {{ path = \"${{result}}\"; attrs = removeAttrs result [ \"outPath\" ]; }} \
         else if builtins.isString result && builtins.hasContext result \
         then {{ path = result; }} else {{ value = result; }}"
    );
    let mut answer = answer(args, &expr, pinned).trace(args.pos, || {
        format!("while calling the '{builtin}' builtin through Nix")
    })?;
    let attrs = answer.remove("attrs");
    let path = answer.get("path").and_then(Json::as_str).map(|path| {
        if let Some(hash) = attrs
            .as_ref()
            .and_then(|attrs| attrs.get("narHash")?.as_str())
            && let Ok(digest) = Digest::parse(hash, Some(Algorithm::Sha256))
            && has_no_references(path, &digest)
        {
            eval.store
                .known_references(path.as_bytes(), BTreeSet::new());
        }
        if !pinned || eval.store.present(path.as_bytes()) {
            return Slot::Ready(store_string(args, path.as_bytes()));
        }
        let fetch = Value::Prim(eval.arena.alloc(Prim {
            def: &FETCH,
            args: &[],
        }));
        eval.defer(fetch.into(), &[eval.alloc_str(expr.as_bytes()).into()])
    });
    match (path, attrs, answer.remove("value")) {
        (Some(path), Some(Json::Object(attrs)), _) => {
            let mut all = vec![(eval.known.out_path, path)];
            for (name, value) in attrs {
                all.push((
                    eval.symbols.intern(name.as_bytes()),
                    plain(args, value).into(),
                ));
            }
            Ok(eval.attrs_of(all))
        }
        (Some(path), ..) => eval.force_at(path, args.pos),
        (None, _, value) => Ok(plain(args, value.unwrap_or_default())),
    }
}

fn plain<'a>(args: &Args<'_, 'a>, json: Json) -> Value<'a> {
    let eval = args.eval;
    match json {
        Json::Null => Value::Null,
        Json::Bool(bool) => Value::Bool(bool),
        Json::Number(number) => number.as_i64().map_or_else(
            || Value::Float(number.as_f64().unwrap_or_default()),
            Value::Int,
        ),
        Json::String(text) => eval.alloc_str(text.as_bytes()),
        Json::Array(items) => {
            let items: Vec<_> = items
                .into_iter()
                .map(|item| plain(args, item).into())
                .collect();
            eval.alloc_list(items)
        }
        Json::Object(attrs) => {
            let attrs: Vec<_> = attrs
                .into_iter()
                .map(|(name, value)| {
                    (
                        eval.symbols.intern(name.as_bytes()),
                        plain(args, value).into(),
                    )
                })
                .collect();
            eval.attrs_of(attrs)
        }
    }
}

#[cfg(test)]
mod tests;
