use std::io::Write;

use base64::{
    Engine, alphabet,
    engine::general_purpose::{GeneralPurpose, NO_PAD},
    prelude::BASE64_STANDARD,
};
use color_eyre::eyre::{Result, bail, eyre};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

use crate::drv::nix32;

pub const NIX32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Algorithm {
    Blake3,
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algorithm {
    pub const ALL: [Self; 5] = [
        Self::Blake3,
        Self::Md5,
        Self::Sha1,
        Self::Sha256,
        Self::Sha512,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Blake3 => "blake3",
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|algorithm| algorithm.name() == name)
    }

    pub fn size(self) -> usize {
        match self {
            Self::Md5 => 16,
            Self::Sha1 => 20,
            Self::Blake3 | Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }

    pub fn hasher(self) -> Hasher {
        match self {
            Self::Blake3 => Hasher::Blake3(Box::default()),
            Self::Md5 => Hasher::Md5(Md5::default()),
            Self::Sha1 => Hasher::Sha1(Sha1::default()),
            Self::Sha256 => Hasher::Sha256(Sha256::default()),
            Self::Sha512 => Hasher::Sha512(Sha512::default()),
        }
    }

    pub fn digest(self, data: &[u8]) -> Digest {
        let mut hasher = self.hasher();
        hasher.update(data);
        hasher.finish()
    }
}

impl std::str::FromStr for Algorithm {
    type Err = color_eyre::Report;

    fn from_str(name: &str) -> Result<Self> {
        Self::parse(name).ok_or_else(|| eyre!(
            "unknown hash algorithm '{name}', expect 'blake3', 'md5', 'sha1', 'sha256', or 'sha512'"
        ))
    }
}

pub enum Hasher {
    Blake3(Box<blake3::Hasher>),
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Blake3(state) => {
                state.update(data);
            }
            Self::Md5(state) => state.update(data),
            Self::Sha1(state) => state.update(data),
            Self::Sha256(state) => state.update(data),
            Self::Sha512(state) => state.update(data),
        }
    }

    pub fn finish(self) -> Digest {
        let (algorithm, bytes) = match self {
            Self::Blake3(state) => (Algorithm::Blake3, state.finalize().as_bytes().to_vec()),
            Self::Md5(state) => (Algorithm::Md5, state.finalize().to_vec()),
            Self::Sha1(state) => (Algorithm::Sha1, state.finalize().to_vec()),
            Self::Sha256(state) => (Algorithm::Sha256, state.finalize().to_vec()),
            Self::Sha512(state) => (Algorithm::Sha512, state.finalize().to_vec()),
        };
        Digest { algorithm, bytes }
    }
}

impl Write for Hasher {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.update(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub algorithm: Algorithm,
    pub bytes: Vec<u8>,
}

impl Digest {
    pub fn parse_allow_empty(text: &str, algorithm: Option<Algorithm>) -> Result<Self> {
        if !text.is_empty() {
            return Self::parse(text, algorithm);
        }
        let algorithm =
            algorithm.ok_or_else(|| eyre!("empty hash requires explicit hash algorithm"))?;
        Ok(Self {
            algorithm,
            bytes: vec![0; algorithm.size()],
        })
    }

    pub fn parse(text: &str, algorithm: Option<Algorithm>) -> Result<Self> {
        let (prefix, sri, rest) = match (text.split_once(':'), text.split_once('-')) {
            (Some((prefix, rest)), _) => (Some(prefix), false, rest),
            (None, Some((prefix, rest))) => (Some(prefix), true, rest),
            (None, None) => (None, false, text),
        };
        let algorithm = match (prefix, algorithm) {
            (None, None) => bail!(
                "hash '{text}' does not include a type, nor is the type otherwise known from context"
            ),
            (None, Some(algorithm)) => algorithm,
            (Some(prefix), expected) => {
                let found = prefix.parse::<Algorithm>()?;
                if let Some(expected) = expected
                    && expected != found
                {
                    bail!("hash '{text}' should have type '{}'", expected.name());
                }
                found
            }
        };
        let size = algorithm.size();
        let (encoding, bytes) = if sri {
            ("SRI", decode_base64(rest))
        } else if rest.len() == size * 2 {
            ("base16", decode_hex(rest))
        } else if rest.len() == nix32_len(size) {
            ("nix32", decode_nix32(rest, size))
        } else if rest.len() == base64_len(size) {
            ("Base64", decode_base64(rest))
        } else {
            bail!(
                "hash '{rest}' has wrong length for hash algorithm '{}'",
                algorithm.name()
            );
        };
        let bytes = bytes.unwrap_or_default();
        if bytes.len() != size {
            bail!(
                "invalid {encoding} hash '{rest}', length {} != expected length {size}",
                bytes.len()
            );
        }
        Ok(Self { algorithm, bytes })
    }

    pub fn base16(&self) -> String {
        hex(&self.bytes)
    }

    pub fn nix32(&self) -> String {
        nix32(&self.bytes)
    }

    pub fn base64(&self) -> String {
        BASE64_STANDARD.encode(&self.bytes)
    }

    pub fn sri(&self) -> String {
        format!("{}-{}", self.algorithm.name(), self.base64())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .filter_map(|digit| DIGITS.get(usize::from(digit)))
        .map(|digit| char::from(*digit))
        .collect()
}

fn nix32_len(size: usize) -> usize {
    (size * 8).div_ceil(5)
}

fn base64_len(size: usize) -> usize {
    size.div_ceil(3) * 4
}

fn decode_base64(body: &str) -> Option<Vec<u8>> {
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        NO_PAD.with_decode_allow_trailing_bits(true),
    );
    let mut digits: Vec<_> = body
        .bytes()
        .take_while(|&c| c != b'=')
        .filter(|&c| c != b'\n')
        .collect();
    if digits.len() % 4 == 1
        && alphabet::STANDARD
            .as_str()
            .as_bytes()
            .contains(digits.last()?)
    {
        digits.pop();
    }
    ENGINE.decode(digits).ok()
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| {
        char::from(byte)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? << 4 | digit(*low)?))
        .collect()
}

fn decode_nix32(text: &str, size: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0_u8; size];
    for (position, c) in text.bytes().rev().enumerate() {
        let digit = NIX32.iter().position(|known| *known == c)?;
        let digit = u16::try_from(digit).ok()?;
        let bit = position * 5;
        let [low, high] = (digit << (bit % 8)).to_le_bytes();
        *bytes.get_mut(bit / 8)? |= low;
        match bytes.get_mut(bit / 8 + 1) {
            Some(byte) => *byte |= high,
            None if high != 0 => bytes.push(high),
            None => {}
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests;
