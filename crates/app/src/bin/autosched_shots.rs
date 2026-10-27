//! `autosched-shots`: render the Autosched shell headlessly to PNG files.
//!
//! ```text
//! cargo run -p autosched-app --features test-support --bin autosched-shots -- \
//!     --out target/shots
//! ```
//!
//! See [`autosched_app::shots`] for the scenarios and the capture itself.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use autosched_app::shots::{self, Options};
use autosched_app::{runtime, services::Services};
use autosched_core::clock::SystemClock;
use clap::Parser;
use gpui_kit::component::ThemeMode;

#[derive(Debug, Parser)]
#[command(
    name = "autosched-shots",
    about = "Render the Autosched UI to PNG files for visual review"
)]
struct Args {
    /// Directory the PNGs are written to.
    #[arg(long, value_name = "DIR", default_value = "target/shots")]
    out: PathBuf,

    /// Render only this scenario. Repeat the flag or separate names with
    /// commas; the default renders every scenario.
    #[arg(long = "scenario", value_name = "NAME", value_delimiter = ',')]
    scenario: Vec<String>,

    /// Which theme to render.
    #[arg(
        long,
        value_name = "THEME",
        default_value = "both",
        value_parser = ["light", "dark", "both"]
    )]
    theme: String,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("autosched-shots: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();

    let themes = match args.theme.as_str() {
        "light" => vec![ThemeMode::Light],
        "dark" => vec![ThemeMode::Dark],
        _ => vec![ThemeMode::Light, ThemeMode::Dark],
    };

    // This binary is its own composition root: it builds the runtime and the
    // services the shell screenshots run on.
    let runtime = runtime::start().context("failed to start the tokio runtime")?;
    let services = Services::new(runtime, None, Arc::new(SystemClock));

    shots::run(
        services,
        &Options {
            out: args.out,
            scenarios: args.scenario,
            themes,
        },
    )
}
