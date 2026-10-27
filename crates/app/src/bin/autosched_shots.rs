//! `autosched-shots`: render the Autosched shell headlessly to PNG files.
//!
//! ```text
//! cargo run -p autosched-app --features test-support --bin autosched-shots -- \
//!     --out target/shots
//! ```
//!
//! See [`autosched_app::shots`] for the scenarios and the capture itself.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use autosched_app::shots::{self, Options};
use autosched_app::testing::demo_services;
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

    /// Sizes to render, in logical window pixels (`WIDTHxHEIGHT`); the default
    /// renders the production 1280x800 window.
    #[arg(
        long,
        value_name = "WxH",
        default_value = "1280x800",
        value_delimiter = ','
    )]
    size: Vec<String>,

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
    let sizes = args
        .size
        .iter()
        .map(|size| parse_size(size))
        .collect::<Result<Vec<_>>>()?;

    // This binary is its own composition root: it renders the shell over the
    // seeded demo dataset (spec 09), with the demo clock — the same services
    // `--demo` builds.
    let services = demo_services();

    shots::run(
        services,
        &Options {
            out: args.out,
            scenarios: args.scenario,
            themes,
            sizes,
        },
    )
}

/// `1280x800` as a window size, failing on anything else instead of guessing.
fn parse_size(text: &str) -> Result<(f32, f32)> {
    let (width, height) = text
        .split_once(['x', 'X'])
        .with_context(|| format!("{text:?} is not a WIDTHxHEIGHT window size"))?;
    Ok((width.parse()?, height.parse()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_size_is_parsed_and_a_typo_is_an_error() {
        assert_eq!(parse_size("1600x1000").expect("a size"), (1600., 1000.));
        assert!(parse_size("1600").is_err());
        assert!(parse_size("wide x high").is_err());
    }
}
