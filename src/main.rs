//! Thumbnails of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod config;
mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;

use crate::config::Config;
use crate::sheet::Sheet;
use crate::thickness::Thickness;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Length of the larger side of the thumbnail, in pixels.
    #[arg(short, long, default_value_t = 256)]
    size: u32,
    /// Configuration file mapping colours to laser operations. Defaults to
    /// `$XDG_CONFIG_HOME/laser-svg-thumbnailer/config.toml`, then
    /// `/usr/local/etc/laser-svg-thumbnailer/config.toml`, then the built-in colour standard.
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Print the default configuration, a template for a configuration file, and exit.
    #[arg(long, exclusive = true)]
    print_default_config: bool,
    /// SVG file to render.
    #[arg(required_unless_present = "print_default_config")]
    input: Option<PathBuf>,
    /// PNG file to write.
    #[arg(required_unless_present = "print_default_config")]
    output: Option<PathBuf>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("laser-svg-thumbnailer: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), Box<dyn Error>> {
    if args.print_default_config {
        print!("{}", config::DEFAULT_TOML);
        return Ok(());
    }
    let (Some(input), Some(output)) = (args.input, args.output) else {
        unreachable!("clap requires the input and output without --print-default-config");
    };
    let config = Config::load(args.config.as_deref())?;
    let document = std::fs::read(&input)?;
    let thickness = Thickness::of_file(&input, &document);
    let tree = usvg::Tree::from_data(&document, &options(&document))?;
    let sheet = Sheet::from_tree(&tree, &config);
    let pixmap = render::render(&sheet, thickness.mm(), args.size)?;
    pixmap.save_png(&output)?;
    Ok(())
}

/// Parsing options; system fonts are only loaded for documents with text, as loading them takes
/// longer than the rest of the thumbnail.
fn options(document: &[u8]) -> usvg::Options<'static> {
    let mut options = usvg::Options::default();
    let has_text = document
        .windows(5)
        .any(|window| window == b"<text" || window == b":text");
    if has_text {
        let mut fontdb = usvg::fontdb::Database::new();
        fontdb.load_system_fonts();
        options.fontdb = Arc::new(fontdb);
    }
    options
}
