use nix_relay_store::hash::{Algorithm, Digest};

use super::{Args, prims};
use crate::{
    error::{Error, Result},
    pos::Pos,
    value::Value,
};

prims! {
    "hashString" / 2 => hash_string,
    "hashFile" / 2 => hash_file,
    "convertHash" / 1 => convert_hash,
}

fn algorithm(name: &[u8], pos: Pos) -> Result<Algorithm> {
    let name = String::from_utf8_lossy(name);
    let algo = Algorithm::parse(&name).ok_or_else(|| Error::eval(pos, format!(
        "unknown hash algorithm '{name}', expect 'blake3', 'md5', 'sha1', 'sha256', or 'sha512'"
    )))?;
    check_algorithm(algo, pos)
}

fn check_algorithm(algo: Algorithm, pos: Pos) -> Result<Algorithm> {
    if algo == Algorithm::Blake3 {
        return Err(Error::eval(
            pos,
            "experimental Nix feature 'blake3-hashes' is disabled; add '--extra-experimental-features blake3-hashes' to enable it",
        ));
    }
    Ok(algo)
}

fn hash_string<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let algo = algorithm(
        args.plain_str(
            0,
            "while evaluating the first argument passed to builtins.hashString",
        )?,
        args.pos,
    )?;
    let text = args.str(
        1,
        "while evaluating the second argument passed to builtins.hashString",
    )?;
    Ok(args
        .eval
        .alloc_str(algo.digest(text.text).base16().as_bytes()))
}

fn hash_file<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let algo = algorithm(
        args.plain_str(
            0,
            "while evaluating the first argument passed to builtins.hashFile",
        )?,
        args.pos,
    )?;
    let file = args.eval.import_path(args.slot(1), args.pos)?;
    let bytes = args.eval.store.read_file(args.eval, &file, args.pos)?;
    Ok(args.eval.alloc_str(algo.digest(&bytes).base16().as_bytes()))
}

fn convert_hash<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let attrs = args.attrs(
        0,
        "while evaluating the first argument passed to builtins.convertHash",
    )?;
    let get = |name: &str| {
        let slot = attrs
            .value(args.eval.symbols.intern(name.as_bytes()))
            .ok_or_else(|| {
                Error::eval(args.pos, format!("attribute '{name}' missing"))
                    .traced(args.pos, format!("while locating the attribute '{name}'"))
            })?;
        args.eval.expect_plain_str(
            args.eval.force_at(slot, args.pos)?,
            args.pos,
            &format!("while evaluating the attribute '{name}'"),
        )
    };
    let hash = get("hash")?;
    let algo = if attrs.get(args.eval.symbols.intern(b"hashAlgo")).is_some() {
        Some(algorithm(get("hashAlgo")?, args.pos)?)
    } else {
        None
    };
    let format = get("toHashFormat")?;
    let render = match format {
        b"base16" => Digest::base16,
        b"base32" | b"nix32" => Digest::nix32,
        b"base64" => Digest::base64,
        b"sri" => Digest::sri,
        _ => {
            return Err(Error::eval(
                args.pos,
                format!(
                    "unknown hash format '{}', expect 'base16', 'base32', 'base64', or 'sri'",
                    String::from_utf8_lossy(format)
                ),
            ));
        }
    };
    let digest = Digest::parse(&String::from_utf8_lossy(hash), algo)
        .map_err(|error| Error::eval(args.pos, error.to_string()))?;
    check_algorithm(digest.algorithm, args.pos)?;
    Ok(args.eval.alloc_str(render(&digest).as_bytes()))
}
