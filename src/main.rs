//! Previews of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod config;
mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use crate::config::Config;
use crate::sheet::Sheet;
use crate::thickness::Thickness;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Length of the larger side of the image, in pixels.
    #[arg(short, long, default_value_t = 256)]
    size: u32,
    /// Configuration file mapping colours to laser operations. Defaults to
    /// `$XDG_CONFIG_HOME/laser-view/config.toml`, then
    /// `/usr/local/etc/laser-view/config.toml`, then the built-in colour standard.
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
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("laser-view: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), Box<dyn Error>> {
    if args.print_default_config {
        print!("{}", config::DEFAULT_TOML);
        return Ok(());
    }
    let (Some(input), Some(output)) = (&args.input, &args.output) else {
        unreachable!("clap requires the input and output without --print-default-config");
    };
    let config = Config::load(args.config.as_deref())?;
    let data = std::fs::read(input).map_err(|error| context(input, error))?;
    let text = std::str::from_utf8(&data).map_err(|error| context(input, error))?;
    let xml = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..roxmltree::ParsingOptions::default()
        },
    )
    .map_err(|error| context(input, error))?;
    let thickness = Thickness::of_file(input, xml.root_element())?;
    let tree = usvg::Tree::from_xmltree(&xml, &svg_options())?;
    let sheet = Sheet::from_tree(&tree, &config)?;
    let pixmap = render::draw(&sheet, thickness.mm(), args.size)?;
    pixmap.save_png(output)?;
    Ok(())
}

fn context(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", path.display())
}

/// SVG parsing options that never load the files images refer to: images are not drawn, and a
/// thumbnailer must not read arbitrary files (`/dev/zero`) on behalf of the file it shows.
fn svg_options() -> usvg::Options<'static> {
    usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    }
}
