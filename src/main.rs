//! Previews of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod config;
mod cuts;
mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use crate::config::Config;
use crate::sheet::Sheet;
use crate::thickness::Thickness;

/// Largest image side, in pixels.
const MAX_SIZE_PX: i64 = 8192;
/// Largest SVG file read, in bytes: parsing takes up to about twenty times its size in memory, and
/// laser cutting files are rarely above a megabyte.
const MAX_FILE_BYTES: u64 = 16 << 20;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Length of the larger side of the image, in pixels.
    #[arg(short, long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..=MAX_SIZE_PX))]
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
    let pixmap = draw_file(input, &config, args.size).map_err(|source| FileError {
        path: input.clone(),
        source,
    })?;
    pixmap.save_png(output).map_err(|source| FileError {
        path: output.clone(),
        source: source.into(),
    })?;
    Ok(())
}

/// Draws the SVG file at `input` with its larger side `size_px` long.
fn draw_file(
    input: &Path,
    config: &Config,
    size_px: u32,
) -> Result<tiny_skia::Pixmap, Box<dyn Error>> {
    let mut data = Vec::new();
    std::fs::File::open(input)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("larger than {} MiB", MAX_FILE_BYTES >> 20).into());
    }
    let text = std::str::from_utf8(&data)?;
    let xml = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..roxmltree::ParsingOptions::default()
        },
    )?;
    let thickness = Thickness::of_file(input, xml.root_element())?;
    let tree = usvg::Tree::from_xmltree(&xml, &svg_options())?;
    drop(xml);
    let sheet = Sheet::from_tree(&tree, config)?;
    Ok(render::draw(&sheet, thickness.mm(), size_px)?)
}

/// An error about a file.
#[derive(Debug)]
struct FileError {
    path: PathBuf,
    source: Box<dyn Error>,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.source)
    }
}

impl Error for FileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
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
