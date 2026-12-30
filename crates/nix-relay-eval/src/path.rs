pub const FETCHURL: &[u8] = b"<nix/fetchurl.nix>";

pub fn external(path: &[u8]) -> &[u8] {
    if path == FETCHURL {
        b"/fetchurl.nix"
    } else {
        path
    }
}

pub fn canonical(path: &[u8]) -> Vec<u8> {
    if path == FETCHURL {
        return path.to_vec();
    }
    let mut out = Vec::with_capacity(path.len());
    for part in path.split(|c| *c == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                let parent = out.iter().rposition(|c| *c == b'/').unwrap_or_default();
                out.truncate(parent);
            }
            part => {
                out.push(b'/');
                out.extend_from_slice(part);
            }
        }
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

pub fn join(base: &[u8], path: &[u8]) -> Vec<u8> {
    if path.first() == Some(&b'/') {
        canonical(path)
    } else {
        canonical(&[base, b"/", path].concat())
    }
}

pub fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|c| *c == b'/') {
        None | Some(0) => b"/",
        Some(slash) => path.get(..slash).unwrap_or_default(),
    }
}

pub fn base_name(path: &[u8]) -> &[u8] {
    let path = external(path);
    let path = path.strip_suffix(b"/").unwrap_or(path);
    path.rsplit(|c| *c == b'/').next().unwrap_or_default()
}
