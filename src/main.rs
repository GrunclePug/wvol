mod instance;
mod popup;
mod theme;
mod ui;
mod volume;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use calloop::EventLoop;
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

    let (res, signals) = run(Cli::parse());
    let code = match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("wvol: {err:#}");
            ExitCode::FAILURE
        }
    };
    if let Some(signals) = signals {
        drain_signals(signals);
    }
    code
}

fn run(cli: Cli) -> (Result<()>, Option<Signals>) {
    let mut signals_guard = None;
    let res = run_inner(cli, &mut signals_guard);
    (res, signals_guard)
}

fn run_inner(cli: Cli, signals_guard: &mut Option<Signals>) -> Result<()> {
    let colors = theme::load_default_or_explicit(cli.colors.as_deref())?;

    // Running wvol again while it is open (such as clicking the bar) closes it.
    let lock = match instance::acquire("wvol")? {
        instance::AcquireOutcome::Acquired(lock) => lock,
        instance::AcquireOutcome::StoppedExisting => return Ok(()),
    };

    // Query initial volume before masking signals so a hung wpctl can still be
    // interrupted or toggled closed.
    let cur = volume::get()?;

    // Mask SIGINT/SIGTERM before spawning the setter thread so the worker
    // inherits the blocked mask and signalfd handles shutdown cleanly. Keep the
    // guard alive until after setter.close(), lock cleanup, and error reporting.
    let signals =
        Signals::new(&[Signal::SIGINT, Signal::SIGTERM]).context("install signal handler")?;

    // Pass the true sink state to Setter so unmuting from above --max always
    // writes the clamped volume before unmuting (while pure mute skips set-volume).
    let setter = match volume::Setter::start(cur, cli.max) {
        Ok(setter) => setter,
        Err(err) => {
            drop(lock);
            *signals_guard = Some(signals);
            return Err(err);
        }
    };
    let setter_handle = setter.handle();

    let (run_res, signals) = popup::run(
        popup::Options {
            model: ui::Model {
                max: cli.max,
                step: cli.step,
                value: cur.value.min(cli.max),
                muted: cur.muted,
                above_max: cur.value > cli.max,
            },
            colors,
            on_change: move |update| setter_handle.apply(update),
        },
        signals,
    );
    let close_res = setter.close();
    // Release and clear the lock file before returning signals to main() so
    // any error prints and lock cleanup completes while signals stay masked.
    drop(lock);
    *signals_guard = Some(signals);

    match (run_res, close_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(run_err), Ok(())) => Err(run_err),
        (Ok(()), Err(close_err)) => Err(close_err),
        (Err(run_err), Err(close_err)) => {
            Err(run_err.context(format!("setter close: {close_err:#}")))
        }
    }
}

fn drain_signals(signals: Signals) {
    if let Ok(mut el) = EventLoop::<()>::try_new()
        && el.handle().insert_source(signals, |_, _, _| {}).is_ok()
    {
        let _ = el.dispatch(Some(Duration::ZERO), &mut ());
    }
}
