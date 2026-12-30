use std::{
    cell::Cell,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::symlink},
};

use super::Store;
use crate::{
    Bump,
    eval::{Eval, Settings},
    pos::Pos,
    value::{Context, Single, Value},
};

use nix_relay_store::drv::output_placeholder;

use color_eyre::eyre::{Result, ensure, eyre};

fn settings(pure: bool) -> Settings {
    Settings {
        system: String::new(),
        pure,
        pipe_operators: false,
        home: None,
        search_path: Vec::new(),
        log: Box::new(|_| ()),
        ask_nix: Box::new(|_| Err("unexpected call to Nix".into())),
        created: Box::new(|_, _| ()),
    }
}

#[test]
fn text_paths_preserve_only_references_found_in_the_file() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(true), Store::default())?;
    let value = eval.eval_text(br#"let a = builtins.toFile "a" "first"; b = builtins.toFile "b" "second"; in builtins.toFile "t" "${b} ${a}""#, b"/")?;
    let Value::Str(text) = value else {
        return Err(eyre!("expected string"));
    };
    ensure!(text.text == b"/nix/store/hsyhs1574nxlgaix4r365spmgw95ppj7-t");
    let extra =
        eval.store
            .add_text(&eval, "other", b"unrelated", &Default::default(), Pos::NONE)?;
    let refs = [
        String::from_utf8(text.text.to_vec())?,
        String::from_utf8(extra.to_vec())?,
    ]
    .into();
    let path = eval
        .store
        .add_text(&eval, "ref", text.text, &refs, Pos::NONE)?;
    let expr = format!("builtins.readFile \"{}\"", std::str::from_utf8(path)?);
    let Value::Str(read) = eval.eval_text(expr.as_bytes(), b"/")? else {
        return Err(eyre!("expected string"));
    };
    ensure!(read.text == text.text);
    ensure!(read.context == [Context::Path(text.text)]);
    Ok(())
}

#[test]
fn filtered_trees_are_readable_before_import() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(false), Store::default())?;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let base = root.as_os_str().as_bytes();
    fs::create_dir(root.join("ignored"))?;
    fs::write(root.join("ignored/data"), b"no")?;
    fs::write(root.join("visible"), b"yes")?;
    symlink("visible", root.join("link"))?;
    symlink("ignored/data", root.join("hidden"))?;
    let expr = br#"
        let src = builtins.filterSource (_: kind: kind != "directory") ./.;
        in [ (builtins.readFile (src + "/link"))
             (builtins.pathExists (src + "/ignored/data"))
             (builtins.readFileType (src + "/hidden"))
             (builtins.readDir src) ]
    "#;
    let value = eval.eval_text(expr, base)?;
    ensure!(
        eval.print(value, true)?
            == r#"[ "yes" false "symlink" { hidden = "symlink"; link = "symlink"; visible = "regular"; } ]"#
    );
    let items = eval.store.items();
    let item = items.first().ok_or_else(|| eyre!("missing source"))?;
    fs::write(root.join("new"), b"not present at evaluation")?;
    item.write_nar(io::sink())?;
    fs::write(root.join("visible"), b"changed")?;
    ensure!(item.write_nar(io::sink()).is_err());
    Ok(())
}

#[test]
fn repeated_copy_reuses_the_hash_and_detects_changes_when_exporting() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(false), Store::default())?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("source");
    fs::write(&file, "before")?;
    let path = file.as_os_str().as_bytes();
    let original = eval.store.copy_path(&eval, path, Pos::NONE)?;
    fs::write(&file, "after")?;
    ensure!(original == eval.store.copy_path(&eval, path, Pos::NONE)?);
    let items = eval.store.items();
    ensure!(items.len() == 1);
    ensure!(
        items
            .first()
            .ok_or_else(|| eyre!("missing source"))?
            .write_nar(io::sink())
            .is_err()
    );
    Ok(())
}

#[test]
fn pure_eval_rejects_local_reads_but_can_reuse_a_known_content_address() -> Result<()> {
    let arena = Bump::new();
    let mut eval = Eval::new(&arena, settings(false), Store::default())?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("file");
    fs::write(&file, b"abc")?;
    let base = dir.path().as_os_str().as_bytes();
    let expected = eval.eval_text(
        br#"builtins.path {path = ./file; recursive = false;}"#,
        base,
    )?;
    eval.settings.pure = true;
    ensure!(eval.eval_text(b"builtins.readFile ./file", base).is_err());
    ensure!(matches!(
        eval.eval_text(b"builtins.pathExists ./file", base)?,
        Value::Bool(false)
    ));
    let actual = eval.eval_text(
        br#"builtins.path {
        path = ./file; recursive = false;
        sha256 = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
    }"#,
        base,
    )?;
    ensure!(eval.print(expected, true)? == eval.print(actual, true)?);
    Ok(())
}

#[test]
fn realisation_only_requests_missing_outputs() -> Result<()> {
    let arena = Bump::new();
    let called = Cell::new(false);
    let store = Store::with_realise(Box::new(|_, contexts, _| {
        called.set(matches!(contexts, [Context::Output(_, b"missing")]));
        Ok(vec![b"/nix/store/made".to_vec()])
    }));
    let eval = Eval::new(&arena, settings(true), store)?;
    let out = eval
        .store
        .add_text(&eval, "result", b"done", &Default::default(), Pos::NONE)?;
    let drv = format!(
        r#"Derive([("out","{}","",""),("missing","","","")],[],[],"system","builder",[],[])"#,
        std::str::from_utf8(out)?
    );
    let path = eval.store.add_text(
        &eval,
        "test.drv",
        drv.as_bytes(),
        &Default::default(),
        Pos::NONE,
    )?;
    let drv = arena.alloc(Single::Path(path));
    let available = Context::Output(drv, b"out");
    eval.store
        .realise(&eval, &[available], Vec::new(), Pos::NONE)?;
    ensure!(!called.get());
    let path = String::from_utf8_lossy(path);
    let missing = output_placeholder(&path, &["missing"])?;
    let text = eval.store.realise(
        &eval,
        &[available, Context::Output(drv, b"missing")],
        format!("{missing}/file").into_bytes(),
        Pos::NONE,
    )?;
    ensure!(called.get());
    ensure!(text == b"/nix/store/made/file");
    Ok(())
}

#[test]
fn fetchurl_can_reuse_a_pending_flat_file_without_calling_nix() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(false), Store::default())?;
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("payload"), b"abc")?;
    let value = eval.eval_text(
        br#"
        let local = builtins.path { path = ./payload; recursive = false; };
        in builtins.seq local (builtins.fetchurl {
            url = "https://example.invalid/payload";
            sha256 = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
        } == local)
    "#,
        dir.path().as_os_str().as_bytes(),
    )?;
    ensure!(matches!(value, Value::Bool(true)));
    Ok(())
}

#[test]
fn imports_keep_the_parent_spelling_when_a_directory_is_a_symlink() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(false), Store::default())?;
    let root = tempfile::tempdir()?;
    let base = root.path();
    fs::create_dir(base.join("modules"))?;
    fs::create_dir(base.join("project"))?;
    fs::write(base.join("modules/main.nix"), "import ../value.nix")?;
    fs::write(base.join("project/value.nix"), "42")?;
    symlink("../modules", base.join("project/imports"))?;
    let value = eval.eval_text(
        b"import ./project/imports/main.nix",
        base.as_os_str().as_bytes(),
    )?;
    ensure!(matches!(value, Value::Int(42)));
    Ok(())
}

#[test]
fn flat_copy_removes_the_executable_bit_before_a_recursive_copy() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(false), Store::default())?;
    let root = tempfile::tempdir()?;
    let file = root.path().join("file");
    fs::write(&file, "abc")?;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    let value = eval.eval_text(
        br#"
        let flat = builtins.path { path = ./file; recursive = false; name = "test"; };
        in [ flat (builtins.path { path = flat; name = "f"; }) ]
    "#,
        root.path().as_os_str().as_bytes(),
    )?;
    ensure!(
        eval.print(value, true)?
            == r#"[ "/nix/store/j55zr6d6cnjhrvvs0dyryqr07xighc81-test" "/nix/store/nanhx135hgji23a8lnh7w9pkk8j2bsqb-f" ]"#
    );
    Ok(())
}

#[test]
fn pure_fetchurl_import_produces_the_bootstrap_derivation() -> Result<()> {
    let arena = Bump::new();
    let eval = Eval::new(&arena, settings(true), Store::default())?;
    let value = eval.eval_text(
        br#"
        let f = import <nix/fetchurl.nix> {
            system = "x86_64-linux";
            name = "foo";
            url = "https://example.invalid/download";
            sha256 = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
        };
        in [ f.drvPath f.outPath ]
    "#,
        b"/",
    )?;
    ensure!(
        eval.print(value, true)?
            == r#"[ "/nix/store/j3n4m2cn92a9ppp3naxvrnc4kvbaq5df-foo.drv" "/nix/store/p8hd84z8vx40y3q2l1mmbfd9y23h7g1a-foo" ]"#
    );
    Ok(())
}
