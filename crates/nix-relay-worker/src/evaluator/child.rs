use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::{self, BufWriter, Stdout, Write},
    process::Command,
    rc::Rc,
};

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use nix_relay_eval::{
    Bump,
    eval::{Eval, Settings},
    installable::Outputs,
    store::Store,
};

use super::wire::{self, Answer, Request};

pub const COMMAND: &str = "evaluate";
const MOST_STACK: usize = 4 << 30;
const LEAST_STACK: usize = 64 << 20;
const CHUNK: usize = 256 * 1024;

type Output = Rc<RefCell<BufWriter<Stdout>>>;

struct Chunks(Output);

impl Write for Chunks {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        wire::write(&mut *self.0.borrow_mut(), wire::DATA, &[data])?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn run() -> Result<()> {
    let mut stack = MOST_STACK;
    let evaluator = loop {
        match std::thread::Builder::new().stack_size(stack).spawn(serve) {
            Ok(evaluator) => break evaluator,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && stack > LEAST_STACK => {
                stack /= 2;
            }
            Err(error) => return Err(error).wrap_err("starting the evaluator's thread"),
        }
    };
    match evaluator.join() {
        Ok(result) => result,
        Err(_panic) => bail!("the evaluator's thread panicked"),
    }
}

fn serve() -> Result<()> {
    let mut stdin = io::stdin().lock();
    let Some(Request::Evaluate {
        expr,
        outputs,
        system,
        pipe_operators,
    }) = wire::read_request(&mut stdin)?
    else {
        bail!("there is nothing to evaluate");
    };
    let out: Output = Rc::new(RefCell::new(BufWriter::with_capacity(CHUNK, io::stdout())));
    let arena = Bump::new();
    let settings = Settings {
        system,
        pure: true,
        pipe_operators,
        home: None,
        search_path: Vec::new(),
        log: Box::new(|line| {
            let _ = writeln!(io::stderr(), "{line}");
        }),
        ask_nix: Box::new(ask_nix),
        created: {
            let out = out.clone();
            Box::new(move |path, contents| {
                let parts = [path.as_bytes(), b"\0", contents];
                let _ = wire::write(&mut *out.borrow_mut(), wire::DERIVATION, &parts);
            })
        },
    };
    let eval = Eval::new(&arena, settings, Store::default()).map_err(|error| eyre!("{error}"))?;
    let names: BTreeSet<String> = outputs
        .iter()
        .flat_map(|outputs| outputs.split(','))
        .map(str::to_owned)
        .collect();
    let wanted = match outputs.as_deref() {
        None => Outputs::Default,
        Some("*") => Outputs::All,
        Some(_) => Outputs::Named(&names),
    };
    let result = eval
        .eval_text(expr.as_bytes(), b"/")
        .and_then(|value| eval.installable(value, wanted));
    let answer = match result {
        Ok(installable) => Answer::Evaluated {
            drv: installable.drv,
            outputs: installable.outputs,
        },
        Err(error) => Answer::Failed {
            error: eval.describe(&error),
        },
    };
    send(&out, &answer)?;
    while let Some(request) = wire::read_request(&mut stdin)? {
        let Request::Export { paths } = request else {
            bail!("the evaluator only evaluates once");
        };
        let mut chunks = BufWriter::with_capacity(CHUNK, Chunks(out.clone()));
        let exported = eval
            .store
            .export(&paths, &mut chunks)
            .and_then(|()| chunks.flush());
        let answer = match exported {
            Ok(()) => Answer::Exported,
            Err(error) => Answer::Failed {
                error: error.to_string(),
            },
        };
        drop(chunks.into_parts());
        send(&out, &answer)?;
    }
    Ok(())
}

fn send(out: &Output, answer: &Answer) -> Result<()> {
    let mut out = out.borrow_mut();
    wire::write(&mut *out, wire::JSON, &[&serde_json::to_vec(answer)?])?;
    out.flush()?;
    Ok(())
}

fn ask_nix(expr: &str) -> Result<String, String> {
    let output = Command::new("nix")
        .args(["eval", "--json", "--expr", expr])
        .output()
        .map_err(|error| format!("starting nix eval: {error}"))?;
    if output.status.success() {
        return String::from_utf8(output.stdout).map_err(|error| error.to_string());
    }
    Err(String::from_utf8_lossy(&output.stderr).into_owned())
}
