use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use clap::{Parser, Subcommand};
use color_eyre::eyre::{Result, WrapErr, bail};
use nix_relay_sim::{
    Fault, Results, Row, Verdict, compare, describe, draw, generate, judge, shrink, summary,
};

const SHRINK_TRIES: usize = 1000;

#[derive(Parser)]
#[command(about = "Tests the scheduler on random simulated pools and builds")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Simulate many scenarios and show where time was lost")]
    Run {
        #[arg(long, default_value_t = 200, help = "How many scenarios to simulate")]
        count: u64,
        #[arg(long, default_value_t = 0, help = "Seed of the first scenario")]
        first: u64,
        #[command(flatten)]
        options: Options,
        #[arg(long, help = "Save the results to this file")]
        save: Option<PathBuf>,
        #[arg(long, help = "Compare with results saved earlier")]
        against: Option<PathBuf>,
    },
    #[command(about = "Show the timelines of one scenario")]
    Show {
        seed: u64,
        #[command(flatten)]
        options: Options,
        #[arg(long, help = "First find a smaller scenario with the same problem")]
        shrink: bool,
    },
}

#[derive(clap::Args, Clone, Copy)]
struct Options {
    #[arg(
        long,
        default_value_t = 5000,
        help = "How many other schedules to try per scenario"
    )]
    tries: usize,
    #[arg(
        long,
        help = "Add workers that drop out, cancelled builds and failing steps"
    )]
    trouble: bool,
}

impl Options {
    const fn tries(self) -> usize {
        if self.trouble { 0 } else { self.tries }
    }
}

fn main() -> Result<()> {
    color_eyre::install()?;
    match Args::parse().command {
        Command::Run {
            count,
            first,
            options,
            save,
            against,
        } => run(
            first..first + count,
            options,
            save.as_deref(),
            against.as_deref(),
        ),
        Command::Show {
            seed,
            options,
            shrink,
        } => show(seed, options, shrink),
    }
}

fn run(
    seeds: std::ops::Range<u64>,
    options: Options,
    save: Option<&Path>,
    against: Option<&Path>,
) -> Result<()> {
    let before = against.map(load).transpose()?;
    let next = AtomicU64::new(seeds.start);
    let results = Mutex::new((Results::new(), Vec::new()));
    let threads = std::thread::available_parallelism()?.get();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= seeds.end {
                        return;
                    }
                    let scenario = generate(seed, options.trouble);
                    let verdict = judge(&scenario, options.tries());
                    let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
                    match verdict {
                        Ok(verdict) => {
                            results.0.insert(seed, Row::new(&scenario, &verdict));
                        }
                        Err(stuck) => results.1.push((seed, stuck)),
                    }
                }
            });
        }
    });
    let (results, mut stuck) = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    print!("{}", summary(&results));
    if let Some(before) = before {
        print!("{}", compare(&before, &results));
    }
    if let Some(path) = save {
        let file = File::create(path).wrap_err_with(|| format!("creating {}", path.display()))?;
        serde_json::to_writer(file, &results)?;
    }
    stuck.sort_by_key(|&(seed, _)| seed);
    for (seed, stuck) in &stuck {
        println!("seed {seed} {stuck}");
    }
    if !stuck.is_empty() {
        bail!("{} scenarios never finished", stuck.len());
    }
    Ok(())
}

fn load(path: &Path) -> Result<Results> {
    let file = File::open(path).wrap_err_with(|| format!("opening {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .wrap_err_with(|| format!("reading {}", path.display()))
}

fn show(seed: u64, options: Options, smaller: bool) -> Result<()> {
    let mut scenario = generate(seed, options.trouble);
    let judged = |scenario: &_| {
        judge(scenario, options.tries())
            .map_err(|stuck| color_eyre::eyre::eyre!("seed {seed} {stuck}"))
    };
    let mut verdict = judged(&scenario)?;
    if smaller {
        let fault = verdict.main_fault();
        scenario = shrink(&scenario, fault, options.tries().min(SHRINK_TRIES));
        verdict = judged(&scenario)?;
    }
    print!("{}", describe(&scenario));
    let Verdict {
        learned,
        knowing,
        best,
    } = &verdict;
    let runs = [
        ("Scheduler with learned history", Some(learned)),
        ("Scheduler with perfect knowledge", Some(knowing)),
        ("Best schedule found", best.as_ref()),
    ];
    let ends = runs.iter().filter_map(|(_, run)| *run);
    let ends = ends.flat_map(|run| &run.spans).map(|span| span.to);
    let until = ends.fold(0.0, f64::max);
    for (title, outcome) in runs {
        if let Some(outcome) = outcome {
            print!("{}", draw(&scenario, title, outcome, until));
        }
    }
    println!();
    for (name, fault) in [
        ("the algorithm", Fault::Algorithm),
        ("wrong estimates", Fault::Estimates),
    ] {
        if let Some(lost) = verdict.lost(fault) {
            println!("Time lost to {name}: {:+.1}%", lost * 100.0);
        }
    }
    Ok(())
}
