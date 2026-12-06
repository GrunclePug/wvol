mod instance;
mod popup;
mod theme;
mod ui;
mod volume;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use calloop::signals::{Signal, Signals};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "wvol",
    version,
    about = "A volume slider that drops down where you click, for Wayland bars"
)]
struct Cli {
    /// Highest volume in percent (100 to 300)
    #[arg(long, default_value_t = 150, value_parser = clap::value_parser!(i32).range(100..=300))]
    max: i32,

    /// Percent a scroll notch or key press changes the volume by (1 to 50)
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(i32).range(1..=50))]
    step: i32,

    /// colors.css to take the theme from (default $XDG_CONFIG_HOME/theme/colors.css)
    #[arg(long)]
    colors: Option<PathBuf>,
}

fn main() -> ExitCode {
    env_logger::init();

    if let Err(err) = run(Cli::parse()) {
        eprintln!("wvol: {err:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(cli: Cli) -> Result<()> {
    let colors = theme::load_default_or_explicit(cli.colors.as_deref())?;

    // Running wvol again while it is open (such as clicking the bar) closes it.
    let _lock = match instance::acquire("wvol")? {
        instance::AcquireOutcome::Acquired(lock) => lock,
        instance::AcquireOutcome::StoppedExisting => return Ok(()),
    };

    // Query initial volume before masking signals so a hung wpctl can still be
    // interrupted or toggled closed.
    let cur = volume::get()?;
    let initial = volume::State {
        value: cur.value.min(cli.max),
        muted: cur.muted,
    };

    // Mask SIGINT/SIGTERM before spawning the setter thread so the worker
    // inherits the blocked mask and signalfd handles shutdown cleanly. Keep the
    // guard alive until after setter.close() finishes flushing the final change.
    let signals =
        Signals::new(&[Signal::SIGINT, Signal::SIGTERM]).context("install signal handler")?;

    let setter = volume::Setter::start(initial, cli.max)?;
    let setter_handle = setter.handle();

    let (run_res, _signals) = popup::run(
        popup::Options {
            model: ui::Model {
                max: cli.max,
                step: cli.step,
                value: initial.value,
                muted: initial.muted,
            },
            colors,
            on_change: move |st| setter_handle.set(st),
        },
        signals,
    );
    let close_res = setter.close();

    match (run_res, close_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(run_err), Ok(())) => Err(run_err),
        (Ok(()), Err(close_err)) => Err(close_err),
        (Err(run_err), Err(close_err)) => {
            Err(run_err.context(format!("setter close: {close_err:#}")))
        }
    }
}
