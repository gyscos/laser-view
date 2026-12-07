//! Previews of laser cutting SVGs: a 3D view of the cut parts with their engraves and scores.

mod attributes;
mod colour;
mod config;
mod cuts;
mod install;
mod palette;
mod render;
mod sheet;
mod thickness;

use std::error::Error;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use crate::colour::Colour;
use crate::config::Config;
use crate::install::Scope;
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
                  of a file's root <svg> take precedence over the colour options.",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Args {
    #[command(subcommand)]
    command: Option<Subcommand>,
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

#[derive(clap::Subcommand)]
enum Subcommand {
    /// Install the thumbnailer, so that file managers show laser SVGs in 3D: the
    /// image/x-laser-svg type of `*.laser.svg` files and a `.thumbnailer` entry running this
    /// binary with the given options.
    Install(InstallArgs),
    /// Remove what `install` installed.
    Uninstall(ScopeArgs),
}

#[derive(clap::Args)]
struct ScopeArgs {
    /// For all users, under /usr/local, with a copy of this binary: needed by GNOME Files, whose
    /// thumbnailer sandbox only sees /usr. Runs as root, through sudo if needed. Without it, for
    /// the current user, in $XDG_DATA_HOME (~/.local/share).
    #[arg(long)]
    system: bool,
    /// Program running laser-view as root for --system. Defaults to the first of sudo, doas and
    /// run0 found.
    #[arg(long, value_name = "PROGRAM", requires = "system")]
    sudo: Option<OsString>,
    /// Set on the command run as root, which must not ask for root again.
    #[arg(long = install::ELEVATED_FLAG, hide = true, requires = "system")]
    elevated: bool,
}

impl ScopeArgs {
    fn scope(&self) -> Scope {
        if self.system {
            Scope::System
        } else {
            Scope::User
        }
    }
}

#[derive(clap::Args)]
#[command(after_help = "Delete ~/.cache/thumbnails to redraw the thumbnails already made.")]
struct InstallArgs {
    #[command(flatten)]
    scope: ScopeArgs,
    /// Configuration file the thumbnails map colours to laser operations with. GNOME Files only
    /// sees one under /usr, such as /usr/local/etc/laser-view/config.toml.
    #[arg(short, long)]
    config: Option<PathBuf>,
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
    /// The options giving the colours that differ from the default.
    fn options(&self) -> impl Iterator<Item = String> {
        let palette = self.palette();
        let default = Palette::WOOD;
        [
            ("material", palette.material, default.material),
            ("edge", palette.edge, default.edge),
            ("engrave", palette.engrave, default.engrave),
            ("score", palette.score, default.score),
            ("slit", palette.slit, default.slit),
        ]
        .into_iter()
        .filter(|(_, colour, default)| colour != default)
        .map(|(name, colour, _)| format!("--{name}-colour={colour}"))
    }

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
    let result = match &args.command {
        Some(Subcommand::Install(install)) => run_install(install),
        Some(Subcommand::Uninstall(scope)) => run_uninstall(scope),
        None => run(&args).map(|()| ExitCode::SUCCESS),
    };
    result.unwrap_or_else(|error| {
        eprintln!("laser-view: {error}");
        ExitCode::FAILURE
    })
}

fn run_install(args: &InstallArgs) -> Result<ExitCode, Box<dyn Error>> {
    let scope = args.scope.scope();
    let options = thumbnail_options(args)?;
    if let (Scope::System, Some(config)) = (scope, &options.config) {
        install::check_shared(config)?;
    }
    let exe = std::env::current_exe()?;
    if scope == Scope::System && !install::is_root() {
        install::check_unpackaged()?;
        if let Some(user_thumbnailer) = install::user_thumbnailer() {
            eprintln!(
                "laser-view: {} takes precedence for you: remove it with `laser-view uninstall` \
                 to use the system thumbnailer",
                user_thumbnailer.display()
            );
        }
        let arguments = ["install", "--system"]
            .into_iter()
            .map(String::from)
            .chain(options.arguments)
            .map(OsString::from)
            .collect();
        return rerun_as_root(&args.scope, &exe, arguments);
    }
    let installed = install::install(scope, &exe, &options.arguments)?;
    for file in &installed.files {
        println!("installed {}", file.display());
    }
    install::update_mime_database(scope)?;
    warn_about_installation(&installed, scope, options.config.as_deref());
    Ok(ExitCode::SUCCESS)
}

/// Warns about what keeps the `installed` thumbnailer from working everywhere.
fn warn_about_installation(installed: &install::Installed, scope: Scope, config: Option<&Path>) {
    if installed.copy == Some(install::BinaryCopy::Unchanged) {
        eprintln!(
            "laser-view: {} is the binary running, kept as it is: to upgrade it, run `install \
             --system` with the new binary, such as ~/.cargo/bin/laser-view",
            installed.binary.display()
        );
    }
    if !install::is_under_usr(&installed.binary) {
        eprintln!(
            "laser-view: GNOME Files cannot run {} from its thumbnailer sandbox, which only sees \
             /usr",
            installed.binary.display()
        );
        if scope == Scope::User {
            eprintln!(
                "laser-view: for GNOME Files, run `laser-view uninstall`, then \
                 `laser-view install --system`"
            );
        }
    }
    if let Some(config) = config
        && !install::is_under_usr(config)
    {
        eprintln!(
            "laser-view: GNOME Files cannot read {} from its thumbnailer sandbox, which only \
             sees /usr",
            config.display()
        );
    }
}

fn run_uninstall(args: &ScopeArgs) -> Result<ExitCode, Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    let scope = args.scope();
    if scope == Scope::System && !install::is_root() {
        if let Some(user_thumbnailer) = install::user_thumbnailer() {
            eprintln!(
                "laser-view: {} stays: if it runs the system binary, remove it too with \
                 `laser-view uninstall`",
                user_thumbnailer.display()
            );
        }
        let arguments = ["uninstall", "--system"].map(OsString::from).to_vec();
        return rerun_as_root(args, &exe, arguments);
    }
    let removed = install::uninstall(scope, &exe)?;
    if removed.files.is_empty() {
        println!("nothing to remove");
    }
    for file in &removed.files {
        println!("removed {}", file.display());
    }
    install::update_mime_database(scope)?;
    Ok(ExitCode::SUCCESS)
}

/// Runs `exe` with `arguments` as root.
fn rerun_as_root(
    args: &ScopeArgs,
    exe: &Path,
    arguments: Vec<OsString>,
) -> Result<ExitCode, Box<dyn Error>> {
    if args.elevated {
        return Err(install::Error::NotRoot.into());
    }
    let status = install::run_as_root(args.sudo.as_deref(), exe, &arguments)?;
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from))
}

/// The options the installed thumbnailer runs laser-view with.
struct ThumbnailOptions {
    /// Absolute path of the configuration file.
    config: Option<PathBuf>,
    arguments: Vec<String>,
}

/// The options of the installed thumbnailer, after checking that the configuration file is valid.
fn thumbnail_options(args: &InstallArgs) -> Result<ThumbnailOptions, Box<dyn Error>> {
    let mut arguments = Vec::new();
    let config = match &args.config {
        Some(config) => {
            let path = std::fs::canonicalize(config).map_err(|source| FileError {
                path: config.clone(),
                source: source.into(),
            })?;
            Config::load(Some(&path))?;
            let text = path
                .to_str()
                .ok_or_else(|| install::Error::NotUtf8 { path: path.clone() })?;
            arguments.push(format!("--config={text}"));
            Some(path)
        }
        None => None,
    };
    arguments.extend(args.palette.options());
    Ok(ThumbnailOptions { config, arguments })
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

    #[test]
    fn thumbnail_options_give_the_changed_colours() {
        let args = Args::try_parse_from([
            "laser-view",
            "install",
            "--edge-colour=#123",
            "--material-colour",
            &Palette::WOOD.material.to_string(),
        ])
        .unwrap();
        let Some(Subcommand::Install(install)) = args.command else {
            panic!("not an install");
        };
        let options: Vec<String> = install.palette.options().collect();
        assert_eq!(options, ["--edge-colour=#112233"]);
        let mut render = vec!["laser-view".to_string()];
        render.extend(options);
        render.extend(["in.svg".to_string(), "out.png".to_string()]);
        let parsed = Args::try_parse_from(render).unwrap();
        assert_eq!(parsed.palette.palette(), install.palette.palette());
    }

    #[test]
    fn subcommands_exclude_rendering() {
        assert!(
            Args::try_parse_from(["laser-view", "install", "--system", "--sudo", "doas"]).is_ok()
        );
        assert!(Args::try_parse_from(["laser-view", "install", "--sudo", "doas"]).is_err());
        assert!(Args::try_parse_from(["laser-view", "--size", "9", "install"]).is_err());
        assert!(Args::try_parse_from(["laser-view", "uninstall", "--system"]).is_ok());
        let elevated = format!("--{}", install::ELEVATED_FLAG);
        let elevated = ["laser-view", "install", "--system", &elevated];
        let Some(Subcommand::Install(install)) = Args::try_parse_from(elevated).unwrap().command
        else {
            panic!("not an install");
        };
        assert!(install.scope.elevated);
    }
}
