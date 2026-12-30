use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
};

use color_eyre::eyre::{Result, ensure};

use super::{write, write_file};
use crate::{
    content::{Method, fixed_output_path},
    hash::{Algorithm, Digest},
};

#[test]
fn archive_matches_nix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("empty"))?;
    let run = root.join("run");
    fs::write(&run, b"abc")?;
    fs::set_permissions(run, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("odd name $"), b"odd name")?;
    symlink("run", root.join("a"))?;
    fs::create_dir(root.join("exclude"))?;
    fs::write(root.join("exclude/child"), b"filtered")?;
    let mut bytes = Vec::new();
    let info = write(
        &mut bytes,
        root,
        Some(&mut |path, _| Ok(!path.ends_with("exclude"))),
    )?;
    ensure!(info.size == bytes.len() as u64);
    ensure!(info.hash == Algorithm::Sha256.digest(&bytes));
    ensure!(
        fixed_output_path("tree", Method::NixArchive, &info.hash, &Default::default())?
            == "/nix/store/zy0j46rbcxbmdbhgb2xqqzf67vlh83r3-tree"
    );
    Ok(())
}

#[test]
fn regular_file_truncation_is_an_error() {
    let result = write_file(io::sink(), b"abc".as_slice(), 4);
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
}

#[test]
fn fixed_outputs_match_nix() -> Result<()> {
    for (hash, flat, recursive) in [
        (
            "md5-kAFQmDzST7DWlj99KOF/cg==",
            "m0f1i3f3jndrvindbcbcwzcnw7i16xsm",
            "xzkdgiq2g7121wx6ahl47hwhxh5sjwi7",
        ),
        (
            "sha1-qZk+NkcGgWq6PiVxeFDCbJzQ2J0=",
            "a1c3qffjkww6lsxvg60dnzkfwx3165hl",
            "76d2n7wqry3g5kw3019i4z1c47phlvm0",
        ),
        (
            "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
            "j55zr6d6cnjhrvvs0dyryqr07xighc81",
            "80s36krdndaafmg0bxqlibpybx3yk984",
        ),
        (
            "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw==",
            "6nbp1m932gbysm4gfywi30d7yx52zvva",
            "3z7p7kqnzciaymqaf4jbm6hbpq4dx4k8",
        ),
    ] {
        let digest = Digest::parse(hash, None)?;
        for (method, expected) in [(Method::Flat, flat), (Method::NixArchive, recursive)] {
            ensure!(
                fixed_output_path("test", method, &digest, &Default::default())?
                    == format!("/nix/store/{expected}-test")
            );
        }
    }
    Ok(())
}
