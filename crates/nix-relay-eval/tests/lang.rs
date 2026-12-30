use std::{env, fs, io, os::unix::ffi::OsStrExt, path::Path, process::Command};

use nix_relay_eval::{
    Bump,
    error::{Error, Result},
    eval::{Eval, Settings},
    pos::Pos,
    store::Store,
    value::Value,
};

const SKIP: &[&str] = &[
    "eval-fail-abs-path-fatal",
    "eval-fail-home-path-fatal",
    "eval-fail-short-path-literal",
    "eval-fail-url-literal",
    "eval-okay-flake-ref-to-string",
    "eval-okay-fromTOML-timestamps",
    "eval-okay-parse-flake-ref",
    "eval-fail-flake-ref-to-string-negative-integer",
];

#[test]
fn lang() -> io::Result<()> {
    let Some(dir) = env::var_os("NIX_LANG_TESTS") else {
        return Ok(());
    };
    let dir = fs::canonicalize(dir)?;
    let stack = (512_u32 << 20).to_string();
    if env::var_os("RUST_MIN_STACK").as_deref() != Some(stack.as_ref())
        || env::var_os("TEST_VAR").as_deref() != Some("foo".as_ref())
        || env::var_os("NO_SUCH_VAR").is_some()
    {
        let status = Command::new(env::current_exe()?)
            .args(["--exact", "lang", "--nocapture"])
            .env("RUST_MIN_STACK", stack)
            .env("TEST_VAR", "foo")
            .env_remove("NO_SUCH_VAR")
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "language tests exited with {status}"
            )));
        }
        return Ok(());
    }
    run(&dir)
}

fn run(dir: &Path) -> io::Result<()> {
    let base = dir
        .parent()
        .ok_or_else(|| io::Error::other("missing parent directory"))?;
    let mut failures = Vec::new();
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.extension().is_none_or(|ext| ext != "nix")
            || !["eval-okay-", "eval-fail-", "parse-okay-", "parse-fail-"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            || SKIP.contains(&name)
            || path.with_extension("exp-disabled").exists()
        {
            continue;
        }
        let arena = Bump::new();
        let eval =
            Eval::new(&arena, settings(dir, name), Store::default()).map_err(io::Error::other)?;
        let parse = name.starts_with("parse-");
        let result = if parse {
            eval.parse_text(&fs::read(&path)?, base.as_os_str().as_bytes())
                .map(|_| Vec::new())
        } else {
            evaluate(&eval, &path, name, base)
        };
        count += 1;
        match result {
            Ok(_) if name.contains("-fail-") => {
                failures.push(format!("{name}: unexpected success"))
            }
            Err(_) if name.contains("-fail-") => {}
            Err(error) => failures.push(format!("{name}: {error}")),
            Ok(output) if !parse => {
                let extension = if path.with_extension("exp.xml").exists() {
                    "exp.xml"
                } else {
                    "exp"
                };
                let expected = fs::read_to_string(path.with_extension(extension))?
                    .replace("/pwd", &base.to_string_lossy());
                if output != expected.as_bytes() {
                    failures.push(format!(
                        "{name}: expected {expected:?}, got {:?}",
                        String::from_utf8_lossy(&output)
                    ));
                }
            }
            Ok(_) => {}
        }
    }
    failures.sort();
    if count == 0 {
        return Err(io::Error::other(format!(
            "no Nix language tests in {}",
            dir.display()
        )));
    }
    if !failures.is_empty() {
        eprintln!("{}", failures.join("\n"));
        return Err(io::Error::other(format!(
            "{} of {count} failed",
            failures.len()
        )));
    }
    Ok(())
}

fn settings(dir: &Path, name: &str) -> Settings {
    let mut search_path = Vec::new();
    let mut add = |prefix: &str, subdir: &str| {
        search_path.push((
            prefix.as_bytes().to_vec(),
            dir.join(subdir).as_os_str().as_bytes().to_vec(),
        ));
    };
    if name == "eval-okay-search-path" {
        add("", "dir1");
        add("", "dir2");
        add("dir5", "dir3");
    }
    add("", "dir3");
    add("", "dir4");
    Settings {
        system: "x86_64-linux".to_owned(),
        pure: false,
        pipe_operators: true,
        home: Some(b"/fake-home".to_vec()),
        search_path,
        log: Box::new(|_| {}),
        ask_nix: Box::new(|_| Err("Nix delegation disabled in language tests".to_owned())),
        created: Box::new(|_, _| ()),
    }
}

fn evaluate(eval: &Eval<'_>, path: &Path, name: &str, base: &Path) -> Result<Vec<u8>> {
    let mut value = eval.eval_file(path.as_os_str().as_bytes(), Pos::NONE)?;
    if name == "eval-okay-autoargs" {
        let args = [
            (
                b"lib".to_vec(),
                eval.parse_text(b"import(lang/lib.nix)", base.as_os_str().as_bytes())?,
            ),
            (b"xyzzy".to_vec(), eval.alloc_str(b"xyzzy!").into()),
        ];
        let result = eval.call_auto(value, &args)?;
        let Value::Attrs(attrs) = result else {
            return Err(eval.expected(result, "a set", Pos::NONE));
        };
        let slot = attrs
            .value(eval.symbols.intern(b"result"))
            .ok_or_else(|| Error::eval(Pos::NONE, "missing result"))?;
        value = eval.force(slot)?;
    }
    let location = name == "eval-okay-xml-location";
    if location || path.with_extension("exp.xml").exists() {
        return eval.print_xml(value, &mut Vec::new(), location);
    }
    if name == "eval-fail-toJSON-thunk" {
        return eval.print_json(value, false);
    }
    let mut output = eval.print(value, true)?.into_bytes();
    output.push(b'\n');
    Ok(output)
}
