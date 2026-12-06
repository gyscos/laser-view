//! Which colours mean which laser operation.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use usvg::{Color, Paint};

/// The default configuration, which is also the documented template.
pub const DEFAULT_TOML: &str = include_str!("../data/config.toml");

/// Configuration file read when `--config` is not given, relative to the user configuration
/// directory (`$XDG_CONFIG_HOME`, or `~/.config`).
const USER_FILE: &str = "laser-svg-thumbnailer/config.toml";
/// Configuration file read when the user has none. Sandboxed thumbnailers (GNOME) see `/usr` but
/// neither `/etc` nor the home directory, so it lives under `/usr/local`.
pub const SYSTEM_FILE: &str = "/usr/local/etc/laser-svg-thumbnailer/config.toml";

/// What the laser does along a stroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrokeOperation {
    Cut,
    Score,
    Ignore,
}

/// What the laser does inside a fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FillOperation {
    Engrave,
    Ignore,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    stroke: StrokeRules,
    fill: FillRules,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrokeRules {
    cut: Vec<Colour>,
    score: Vec<Colour>,
    ignore: Vec<Colour>,
    other: StrokeOperation,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FillRules {
    engrave: Vec<Colour>,
    ignore: Vec<Colour>,
    other: FillOperation,
}

/// An SVG colour written `#rrggbb` or `#rgb`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "String")]
struct Colour(Color);

impl TryFrom<String> for Colour {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let invalid = || format!("invalid colour {text:?}: expected \"#rrggbb\" or \"#rgb\"");
        let hex = text
            .strip_prefix('#')
            .filter(|hex| hex.is_ascii())
            .ok_or_else(invalid)?;
        let digits: String = match hex.len() {
            6 => hex.to_string(),
            3 => hex.chars().flat_map(|digit| [digit, digit]).collect(),
            _ => return Err(invalid()),
        };
        let channel =
            |start: usize| u8::from_str_radix(&digits[start..start + 2], 16).map_err(|_| invalid());
        Ok(Self(Color::new_rgb(channel(0)?, channel(2)?, channel(4)?)))
    }
}

impl fmt::Display for Colour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Color { red, green, blue } = self.0;
        write!(f, "#{red:02x}{green:02x}{blue:02x}")
    }
}

#[derive(Debug)]
pub enum Error {
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        origin: String,
        source: toml::de::Error,
    },
    /// A colour is listed under two operations of the same section.
    Ambiguous {
        section: &'static str,
        colour: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Parse { origin, source } => {
                write!(f, "invalid configuration in {origin}: {source}")
            }
            Self::Ambiguous { section, colour } => {
                write!(
                    f,
                    "colour {colour} is listed under two operations in [{section}]"
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Ambiguous { .. } => None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::from_toml(DEFAULT_TOML, "the default configuration")
            .expect("the default configuration is valid")
    }
}

impl Config {
    /// Reads the configuration at `path`, or else the user's, or else the system one, or else
    /// uses the default. Only an explicit `path` has to exist.
    pub fn load(path: Option<&Path>) -> Result<Self, Error> {
        let path = match path {
            Some(path) => Some(path.to_path_buf()),
            None => [user_file(), Some(PathBuf::from(SYSTEM_FILE))]
                .into_iter()
                .flatten()
                .find(|path| path.is_file()),
        };
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let text = std::fs::read_to_string(&path).map_err(|source| Error::Read {
            path: path.clone(),
            source,
        })?;
        Self::from_toml(&text, &path.display().to_string())
    }

    /// Parses `text`, read from `origin`, over the default configuration: keys it leaves out keep
    /// their default value.
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, Error> {
        let parse_error = |source| Error::Parse {
            origin: origin.to_string(),
            source,
        };
        let mut table: toml::Table =
            toml::from_str(DEFAULT_TOML).expect("the default configuration is valid TOML");
        let overrides: toml::Table = toml::from_str(text).map_err(parse_error)?;
        merge(&mut table, overrides);
        let config: Self = toml::Value::Table(table).try_into().map_err(parse_error)?;
        config.check()?;
        Ok(config)
    }

    pub fn stroke_operation(&self, paint: &Paint) -> StrokeOperation {
        let Paint::Color(colour) = paint else {
            return self.stroke.other;
        };
        let rules = &self.stroke;
        [
            (&rules.cut, StrokeOperation::Cut),
            (&rules.score, StrokeOperation::Score),
            (&rules.ignore, StrokeOperation::Ignore),
        ]
        .into_iter()
        .find(|(colours, _)| colours.contains(&Colour(*colour)))
        .map_or(rules.other, |(_, operation)| operation)
    }

    pub fn fill_operation(&self, paint: &Paint) -> FillOperation {
        let Paint::Color(colour) = paint else {
            return self.fill.other;
        };
        let rules = &self.fill;
        [
            (&rules.engrave, FillOperation::Engrave),
            (&rules.ignore, FillOperation::Ignore),
        ]
        .into_iter()
        .find(|(colours, _)| colours.contains(&Colour(*colour)))
        .map_or(rules.other, |(_, operation)| operation)
    }

    fn check(&self) -> Result<(), Error> {
        let stroke = [&self.stroke.cut, &self.stroke.score, &self.stroke.ignore];
        let fill = [&self.fill.engrave, &self.fill.ignore];
        check_disjoint("stroke", &stroke)?;
        check_disjoint("fill", &fill)
    }
}

fn check_disjoint(section: &'static str, lists: &[&Vec<Colour>]) -> Result<(), Error> {
    for (i, list) in lists.iter().enumerate() {
        let later = lists[i + 1..].iter().flat_map(|other| other.iter());
        if let Some(colour) = later.into_iter().find(|colour| list.contains(colour)) {
            return Err(Error::Ambiguous {
                section,
                colour: colour.to_string(),
            });
        }
    }
    Ok(())
}

/// Copies `overrides` into `base`, recursing into tables present in both.
fn merge(base: &mut toml::Table, overrides: toml::Table) {
    for (key, value) in overrides {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(value)) => merge(base, value),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn user_file() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join(USER_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colour(red: u8, green: u8, blue: u8) -> Paint {
        Paint::Color(Color::new_rgb(red, green, blue))
    }

    #[test]
    fn default_follows_the_colour_standard() {
        let config = Config::default();
        assert_eq!(
            config.stroke_operation(&colour(0xff, 0, 0)),
            StrokeOperation::Cut
        );
        assert_eq!(
            config.stroke_operation(&colour(0, 0xa0, 0)),
            StrokeOperation::Cut
        );
        assert_eq!(
            config.stroke_operation(&colour(0, 0, 0xff)),
            StrokeOperation::Score
        );
        assert_eq!(
            config.stroke_operation(&colour(0xb0, 0xb0, 0xb0)),
            StrokeOperation::Ignore
        );
        assert_eq!(
            config.stroke_operation(&colour(0x12, 0x34, 0x56)),
            StrokeOperation::Cut
        );
        assert_eq!(
            config.fill_operation(&colour(0, 0, 0)),
            FillOperation::Engrave
        );
        assert_eq!(
            config.fill_operation(&colour(0xff, 0xff, 0xff)),
            FillOperation::Ignore
        );
        assert_eq!(
            config.fill_operation(&colour(0x80, 0x80, 0x80)),
            FillOperation::Engrave
        );
    }

    #[test]
    fn partial_file_overrides_the_default() {
        let config = Config::from_toml(
            "[stroke]\nscore = [\"#0000ff\", \"#888\"]\nother = \"ignore\"\n",
            "test",
        )
        .unwrap();
        assert_eq!(
            config.stroke_operation(&colour(0x88, 0x88, 0x88)),
            StrokeOperation::Score
        );
        assert_eq!(
            config.stroke_operation(&colour(0x12, 0x34, 0x56)),
            StrokeOperation::Ignore
        );
        assert_eq!(
            config.stroke_operation(&colour(0xff, 0, 0)),
            StrokeOperation::Cut
        );
        assert_eq!(
            config.fill_operation(&colour(0, 0, 0)),
            FillOperation::Engrave
        );
    }

    #[test]
    fn invalid_files_are_errors() {
        let errors = [
            "[stroke]\nscore = [\"blue\"]\n",
            "[stroke]\nscroe = [\"#0000ff\"]\n",
            "[stroke]\nother = \"engrave\"\n",
            "[fill]\nignore = [\"#000000\"]\n",
        ];
        for text in errors {
            assert!(Config::from_toml(text, "test").is_err(), "{text}");
        }
    }
}
