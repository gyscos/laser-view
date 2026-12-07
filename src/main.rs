//! Previews of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod attributes;
mod colour;
mod config;
mod cuts;
mod palette;
mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use crate::colour::Colour;
use crate::config::Config;
use crate::palette::Palette;
use crate::sheet::Sheet;
use crate::thickness::Thickness;

/// Largest image side, in pixels.
const MAX_SIZE_PX: i64 = 8192;
/// Largest SVG file read, in bytes: parsing takes up to about twenty times its size in memory, and
/// laser cutting files are rarely above a megabyte.
const MAX_FILE_BYTES: u64 = 16 << 20;

#[derive(Parser)]
#[command(
    version,
    about,
    after_help = "Colours are written \"#rrggbb\" or \"#rgb\". The data-laser-*-colour attributes \
                  of a file's root <svg> take precedence over the colour options."
)]
struct Args {
    /// Length of the larger side of the image, in pixels.
    #[arg(short, long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..=MAX_SIZE_PX))]
    size: u32,
    /// Configuration file mapping colours to laser operations. Defaults to
    /// `$XDG_CONFIG_HOME/laser-view/config.toml`, then the built-in colour standard.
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
    #[command(flatten)]
    palette: PaletteArgs,
}

#[derive(clap::Args)]
#[command(next_help_heading = "Colours")]
struct PaletteArgs {
    /// Colour of the sheet.
    #[arg(long, value_name = "COLOUR", default_value_t = Palette::WOOD.material)]
    material_colour: Colour,
    /// Colour of the cut edges: charred on wood.
    #[arg(long, value_name = "COLOUR", default_value_t = Palette::WOOD.edge)]
    edge_colour: Colour,
    /// Colour of the engraves.
    #[arg(long, value_name = "COLOUR", default_value_t = Palette::WOOD.engrave)]
    engrave_colour: Colour,
    /// Colour of the scores.
    #[arg(long, value_name = "COLOUR", default_value_t = Palette::WOOD.score)]
    score_colour: Colour,
    /// Colour of the cuts that leave no hole (slits, living hinges), and of the cuts on a board.
    #[arg(long, value_name = "COLOUR", default_value_t = Palette::WOOD.slit)]
    slit_colour: Colour,
}

impl PaletteArgs {
    fn palette(&self) -> Palette {
        Palette {
            material: self.material_colour,
            edge: self.edge_colour,
            engrave: self.engrave_colour,
            score: self.score_colour,
            slit: self.slit_colour,
        }
    }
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
    let pixmap =
        draw_file(input, &config, args.palette.palette(), args.size).map_err(|source| {
            FileError {
                path: input.clone(),
                source,
            }
        })?;
    pixmap.save_png(output).map_err(|source| FileError {
        path: output.clone(),
        source: source.into(),
    })?;
    Ok(())
}

/// Draws the SVG file at `input` with its larger side `size_px` long, in the colours of `palette`
/// except those the file sets.
fn draw_file(
    input: &Path,
    config: &Config,
    palette: Palette,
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
    let svg = xml.root_element();
    attributes::check(svg)?;
    let thickness = Thickness::of_file(input, svg)?;
    let palette = palette.with_attributes(svg)?;
    let tree = usvg::Tree::from_xmltree(&xml, &svg_options())?;
    drop(xml);
    let sheet = Sheet::from_tree(&tree, config)?;
    Ok(render::draw(&sheet, thickness.mm(), palette, size_px)?)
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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn arguments_are_consistent() {
        Args::command().debug_assert();
    }

    #[test]
    fn colours_default_to_wood() {
        let args = Args::try_parse_from(["laser-view", "in.svg", "out.png"]).unwrap();
        assert_eq!(args.palette.palette(), Palette::WOOD);
    }

    #[test]
    fn colours_are_set_one_by_one() {
        let args = Args::try_parse_from([
            "laser-view",
            "--edge-colour=#123",
            "--engrave-colour",
            "#f0f0f0",
            "in.svg",
            "out.png",
        ])
        .unwrap();
        let palette = args.palette.palette();
        assert_eq!(palette.edge, Colour::rgb(0x11, 0x22, 0x33));
        assert_eq!(palette.engrave, Colour::rgb(0xf0, 0xf0, 0xf0));
        assert_eq!(palette.material, Palette::WOOD.material);
        assert!(Args::try_parse_from(["laser-view", "--score-colour=red", "a", "b"]).is_err());
    }
}
