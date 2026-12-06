//! Thumbnails of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;

use crate::sheet::Sheet;
use crate::thickness::Thickness;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Length of the larger side of the thumbnail, in pixels.
    #[arg(short, long, default_value_t = 256)]
    size: u32,
    /// SVG file to render.
    input: PathBuf,
    /// PNG file to write.
    output: PathBuf,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let document = std::fs::read(&args.input)?;
    let thickness = Thickness::of_file(&args.input, &document);
    let tree = usvg::Tree::from_data(&document, &options(&document))?;
    let sheet = Sheet::from_tree(&tree);
    let pixmap = render::render(&sheet, thickness.mm(), args.size)?;
    pixmap.save_png(&args.output)?;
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
