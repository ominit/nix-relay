use std::fmt::Write as _;

use base64::{
    Engine as _, alphabet,
    engine::general_purpose::{GeneralPurpose, NO_PAD, STANDARD},
};
use md5::Md5;
use nix_relay_store::drv::nix32;
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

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

pub(super) const NIX32: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Algorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algorithm {
    pub(super) fn parse(name: &[u8], pos: Pos) -> Result<Self> {
        match name {
            b"md5" => Ok(Self::Md5),
            b"sha1" => Ok(Self::Sha1),
            b"sha256" => Ok(Self::Sha256),
            b"sha512" => Ok(Self::Sha512),
            b"blake3" => Err(Error::eval(pos, "experimental Nix feature 'blake3-hashes' is disabled; add '--extra-experimental-features blake3-hashes' to enable it")),
            _ => Err(Error::eval(pos, format!("unknown hash algorithm '{}', expect 'blake3', 'md5', 'sha1', 'sha256', or 'sha512'", String::from_utf8_lossy(name)))),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    pub(super) fn size(self) -> usize {
        match self {
            Self::Md5 => 16,
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }

    fn digest(self, bytes: &[u8]) -> String {
        match self {
            Self::Md5 => hex(&Md5::digest(bytes)),
            Self::Sha1 => hex(&Sha1::digest(bytes)),
            Self::Sha256 => hex(&Sha256::digest(bytes)),
            Self::Sha512 => hex(&Sha512::digest(bytes)),
        }
    }
}

fn hash_string<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let algo = Algorithm::parse(
        args.plain_str(0, "while evaluating the first argument passed to builtins.hashString")?,
        args.pos,
    )?;
    let text = args.str(1, "while evaluating the second argument passed to builtins.hashString")?;
    Ok(args.eval.alloc_str(algo.digest(text.text).as_bytes()))
}

fn hash_file<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let algo = Algorithm::parse(
        args.plain_str(0, "while evaluating the first argument passed to builtins.hashFile")?,
        args.pos,
    )?;
    let file = args.eval.import_path(args.slot(1), args.pos)?;
    let bytes = args.eval.store.read_file(args.eval, &file, args.pos)?;
    Ok(args.eval.alloc_str(algo.digest(&bytes).as_bytes()))
}

fn convert_hash<'a>(args: &Args<'_, 'a>) -> Result<Value<'a>> {
    let attrs = args.attrs(0, "while evaluating the first argument passed to builtins.convertHash")?;
    let get = |name: &str| {
        let slot = attrs.value(args.eval.symbols.intern(name.as_bytes())).ok_or_else(|| {
            Error::eval(args.pos, format!("attribute '{name}' missing"))
                .traced(args.pos, format!("while locating the attribute '{name}'"))
        })?;
        args.eval.expect_plain_str(args.eval.force_at(slot, args.pos)?, args.pos, &format!("while evaluating the attribute '{name}'"))
    };
    let hash = get("hash")?;
    let algo = if attrs.get(args.eval.symbols.intern(b"hashAlgo")).is_some() {
        Some(Algorithm::parse(get("hashAlgo")?, args.pos)?)
    } else {
        None
    };
    let format = get("toHashFormat")?;
    if !matches!(format, b"base16" | b"base32" | b"nix32" | b"base64" | b"sri") {
        return Err(Error::eval(args.pos, format!("unknown hash format '{}', expect 'base16', 'base32', 'base64', or 'sri'", String::from_utf8_lossy(format))));
    }
    let (algo, bytes) = parse_hash(hash, algo, args.pos)?;
    let text = match format {
        b"base16" => hex(&bytes),
        b"base32" | b"nix32" => nix32(&bytes),
        b"base64" => STANDARD.encode(bytes),
        _ => format!("{}-{}", algo.name(), STANDARD.encode(bytes)),
    };
    Ok(args.eval.alloc_str(text.as_bytes()))
}

pub(super) fn parse_hash(hash: &[u8], expected: Option<Algorithm>, pos: Pos) -> Result<(Algorithm, Vec<u8>)> {
    let prefix = hash.iter().position(|&b| b == b':').or_else(|| hash.iter().position(|&b| b == b'-'));
    let (algo, body, sri) = if let Some((name, [separator, body @ ..])) = prefix.and_then(|i| hash.split_at_checked(i)) {
        let algo = Algorithm::parse(name, pos)?;
        if let Some(expected) = expected && expected != algo {
            return Err(Error::eval(pos, format!("hash '{}' should have type '{}'", String::from_utf8_lossy(hash), expected.name())));
        }
        (algo, body, *separator == b'-')
    } else if let Some(algo) = expected {
        (algo, hash, false)
    } else {
        return Err(Error::eval(pos, format!("hash '{}' does not include a type, nor is the type otherwise known from context", String::from_utf8_lossy(hash))));
    };
    let size = algo.size();
    let (format, bytes) = if sri {
        ("SRI", decode_base64(body))
    } else if body.len() == size * 2 {
        ("base16", decode_hex(body))
    } else if body.len() == (size * 8).div_ceil(5) {
        ("nix32", decode_nix32(body))
    } else if body.len() == size.div_ceil(3) * 4 {
        ("Base64", decode_base64(body))
    } else {
        return Err(Error::eval(pos, format!("hash '{}' has wrong length for hash algorithm '{}'", String::from_utf8_lossy(body), algo.name())));
    };
    let bytes = bytes.unwrap_or_default();
    if bytes.len() != size {
        return Err(Error::eval(pos, format!("invalid {format} hash '{}', length {} != expected length {size}", String::from_utf8_lossy(body), bytes.len())));
    }
    Ok((algo, bytes))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn decode_hex(body: &[u8]) -> Option<Vec<u8>> {
    body.as_chunks::<2>().0.iter().map(|[hi, lo]| {
        let digit = |b| char::from(b).to_digit(16);
        u8::try_from(digit(*hi)? * 16 + digit(*lo)?).ok()
    }).collect()
}

fn decode_nix32(body: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(body.len() * 5 / 8);
    let mut pending = 0_u16;
    let mut bits = 0;
    for digit in body.iter().rev() {
        let value = NIX32.iter().position(|c| c == digit)?;
        pending |= u16::try_from(value).ok()? << bits;
        bits += 5;
        if bits >= 8 {
            bytes.push(u8::try_from(pending & 255).ok()?);
            pending >>= 8;
            bits -= 8;
        }
    }
    if pending != 0 {
        bytes.push(u8::try_from(pending).ok()?);
    }
    Some(bytes)
}

fn decode_base64(body: &[u8]) -> Option<Vec<u8>> {
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD, NO_PAD.with_decode_allow_trailing_bits(true),
    );
    let mut digits: Vec<_> = body.iter().copied().take_while(|&c| c != b'=').filter(|&c| c != b'\n').collect();
    if digits.len() % 4 == 1 && alphabet::STANDARD.as_str().as_bytes().contains(digits.last()?) {
        digits.pop();
    }
    ENGINE.decode(digits).ok()
}
