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
    error::{self as eval, Error},
    eval::{Eval, Question, Settings},
    installable::Outputs,
    pos::Pos,
    store::Store,
    value::{Context, Single},
};

use super::{
    answers::Answers,
    wire::{self, Answer, Output, Request},
};
use crate::machine::memory;

pub const COMMAND: &str = "evaluate";
const MOST_STACK: usize = 4 << 30;
const LEAST_STACK: usize = 64 << 20;
const CHUNK: usize = 256 * 1024;

struct Pipes {
    output: RefCell<BufWriter<Stdout>>,
}

impl Pipes {
    fn request() -> io::Result<Option<Request>> {
        wire::read_request(&mut io::stdin().lock())
    }

    fn answer(&self, answer: &Answer) -> io::Result<()> {
        let mut output = self.output.borrow_mut();
        wire::write(&mut *output, wire::JSON, &[&serde_json::to_vec(answer)?])?;
        output.flush()
    }

    fn realise(
        self: &Rc<Self>,
        store: &Store<'_>,
        contexts: &[Context<'_>],
        pos: Pos,
    ) -> eval::Result<Vec<Vec<u8>>> {
        let failed = |error: io::Error| Error::eval(pos, error.to_string());
        let outputs = contexts
            .iter()
            .map(|context| match context {
                Context::Output(Single::Path(drv), name) => Ok(Output {
                    drv: String::from_utf8_lossy(drv).into_owned(),
                    name: String::from_utf8_lossy(name).into_owned(),
                }),
                Context::Output(Single::Output(..), _)
                | Context::Path(_)
                | Context::DrvClosure(_) => Err(Error::eval(
                    pos,
                    "cannot build the output of a derivation made by another one during evaluation",
                )),
            })
            .collect::<eval::Result<_>>()?;
        self.answer(&Answer::Realise { outputs }).map_err(failed)?;
        while let Some(request) = Self::request().map_err(failed)? {
            if let Request::Realised { paths } = request {
                return Ok(paths.into_iter().map(String::into_bytes).collect());
            }
            self.store(store, request).map_err(failed)?;
        }
        Err(Error::eval(
            pos,
            "the build this evaluation needs was cancelled",
        ))
    }

    fn store(self: &Rc<Self>, store: &Store<'_>, request: Request) -> io::Result<()> {
        let answer = match request {
            Request::Closure { paths } => Answer::Closure {
                paths: store.closure(paths),
            },
            Request::Export { paths } => match export(store, &paths, self) {
                Ok(()) => Answer::Exported,
                Err(error) => Answer::Failed {
                    error: error.to_string(),
                },
            },
            Request::Evaluate { .. } | Request::Realised { .. } => {
                return Err(io::Error::other("the evaluator only evaluates once"));
            }
        };
        self.answer(&answer)
    }
}

struct Chunks(Rc<Pipes>);

impl Write for Chunks {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        wire::write(&mut *self.0.output.borrow_mut(), wire::DATA, &[data])?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn run() -> Result<()> {
    let mut stack = memory()
        .ok()
        .and_then(|memory| usize::try_from(memory / 2).ok())
        .unwrap_or(MOST_STACK)
        .min(MOST_STACK);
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
    let pipes = Rc::new(Pipes {
        output: RefCell::new(BufWriter::with_capacity(CHUNK, io::stdout())),
    });
    let Some(Request::Evaluate {
        expr,
        outputs,
        language,
    }) = Pipes::request()?
    else {
        bail!("there is nothing to evaluate");
    };
    let arena = Bump::new();
    let settings = Settings {
        system: language.system,
        pure: true,
        pipe_operators: language.pipe_operators,
        home: None,
        search_path: Vec::new(),
        log: Box::new(|line| {
            let _ = writeln!(io::stderr(), "{line}");
        }),
        ask_nix: Box::new(ask_nix),
        created: {
            let pipes = pipes.clone();
            Box::new(move |path, contents| {
                let parts = [path.as_bytes(), b"\0", contents];
                let _ = wire::write(&mut *pipes.output.borrow_mut(), wire::DERIVATION, &parts);
            })
        },
    };
    let store = if language.import_from_derivation {
        let pipes = pipes.clone();
        Store::with_realise(Box::new(move |eval, contexts, pos| {
            pipes.realise(&eval.store, contexts, pos)
        }))
    } else {
        Store::default()
    };
    let eval = Eval::new(&arena, settings, store).map_err(|error| eyre!("{error}"))?;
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
    pipes.answer(&answer)?;
    while let Some(request) = Pipes::request()? {
        pipes.store(&eval.store, request)?;
    }
    Ok(())
}

fn export(store: &Store<'_>, paths: &BTreeSet<String>, pipes: &Rc<Pipes>) -> io::Result<()> {
    let mut chunks = BufWriter::with_capacity(CHUNK, Chunks(pipes.clone()));
    store.export(paths, &mut chunks)?;
    chunks
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    Ok(())
}

fn ask_nix(Question { expr, pinned }: Question<'_>) -> Result<String, String> {
    let remembered = std::env::var_os("CACHE_DIRECTORY")
        .filter(|_| pinned)
        .map(|directory| Answers::new(directory.into()));
    if let Some(answer) = remembered.as_ref().and_then(|answers| answers.get(expr)) {
        return Ok(answer);
    }
    let output = Command::new("nix")
        .args(["eval", "--json", "--expr", expr])
        .output()
        .map_err(|error| format!("starting nix eval: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let answer = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if let Some(answers) = remembered
        && let Err(error) = answers.remember(expr, &answer)
    {
        let _ = writeln!(
            io::stderr(),
            "warning: remembering a pinned source failed: {error}"
        );
    }
    Ok(answer)
}
