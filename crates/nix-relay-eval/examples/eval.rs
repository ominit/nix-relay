use std::{io::Write as _, os::unix::ffi::OsStrExt as _};

use nix_relay_eval::{
    Bump,
    error::Error,
    eval::{Eval, Settings},
    store::Store,
};

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let thread = std::thread::Builder::new()
        .stack_size(4 << 30)
        .spawn(move || run(&args));
    let failed = thread.ok().and_then(|thread| thread.join().ok()) != Some(true);
    std::process::exit(i32::from(failed));
}

fn run(args: &[std::ffi::OsString]) -> bool {
    let arena = Bump::new();
    let settings = Settings {
        system: "x86_64-linux".to_owned(),
        pure: false,
        pipe_operators: true,
        home: std::env::var_os("HOME").map(|home| home.as_bytes().to_vec()),
        search_path: Vec::new(),
        log: Box::new(|line| {
            let _ = writeln!(std::io::stderr(), "{line}");
        }),
        ask_nix: Box::new(|expr| {
            let output = std::process::Command::new("nix")
                .args(["eval", "--json", "--impure", "--expr", expr])
                .output()
                .map_err(|error| error.to_string())?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        }),
    };
    let eval = match Eval::new(&arena, settings, Store::default()) {
        Ok(eval) => eval,
        Err(error) => return fail(None, &error),
    };
    let result = match args {
        [flag, expr] if flag == "-E" => eval.eval_text(expr.as_bytes(), b"/"),
        [file, ..] => eval.eval_file(file.as_bytes(), nix_relay_eval::pos::Pos::NONE),
        [] => return false,
    };
    match result.and_then(|value| eval.print(value, true)) {
        Ok(shown) => writeln!(std::io::stdout(), "{shown}").is_ok(),
        Err(error) => fail(Some(&eval), &error),
    }
}

fn fail(eval: Option<&Eval<'_>>, error: &Error) -> bool {
    let at = eval
        .and_then(|eval| eval.sources.locate(error.pos))
        .map(|location| format!(" at {location}"))
        .unwrap_or_default();
    let _ = writeln!(std::io::stderr(), "error: {error}{at}");
    for (pos, message) in &error.trace {
        let at = eval
            .and_then(|eval| eval.sources.locate(*pos))
            .map(|location| format!(" at {location}"))
            .unwrap_or_default();
        let _ = writeln!(std::io::stderr(), "  … {message}{at}");
    }
    false
}
