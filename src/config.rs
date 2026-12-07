//! Which colours mean which laser operation.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use usvg::{Color, Paint};

/// The default configuration, which is also the documented template.
pub const DEFAULT_TOML: &str = include_str!("../data/config.toml");

/// Configuration file read when `--config` is not given, relative to the user configuration
/// directory (`$XDG_CONFIG_HOME`, or `~/.config`).
const USER_FILE: &str = "laser-view/config.toml";
/// Configuration file read when the user has none. Sandboxed thumbnailers (GNOME) see `/usr` but
/// neither `/etc` nor the home directory, so it lives under `/usr/local`.
pub const SYSTEM_FILE: &str = "/usr/local/etc/laser-view/config.toml";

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

/// A configuration file: the keys it sets.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overrides {
    #[serde(default)]
    stroke: StrokeOverrides,
    #[serde(default)]
    fill: FillOverrides,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrokeOverrides {
    cut: Option<Vec<Colour>>,
    score: Option<Vec<Colour>>,
    ignore: Option<Vec<Colour>>,
    other: Option<StrokeOperation>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FillOverrides {
    engrave: Option<Vec<Colour>>,
    ignore: Option<Vec<Colour>>,
    other: Option<FillOperation>,
}

/// An SVG colour written `#rrggbb` or `#rgb`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct Colour(Color);

impl TryFrom<String> for Colour {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let invalid = || format!("invalid colour {text:?}: expected \"#rrggbb\" or \"#rgb\"");
        let hex = text
            .strip_prefix('#')
            .filter(|hex| hex.chars().all(|digit| digit.is_ascii_hexdigit()))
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
        colour: Colour,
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
        toml::from_str(DEFAULT_TOML).expect("the default configuration is valid")
    }
}

impl Config {
    /// Reads the configuration at `path`, or else the user's, or else the system one, or else
    /// uses the default. Only an explicit `path` has to exist.
    pub fn load(path: Option<&Path>) -> Result<Self, Error> {
        if let Some(path) = path {
            let text = read(path)?;
            return Self::from_toml(&text, &path.display().to_string());
        }
        for path in [user_file(), Some(PathBuf::from(SYSTEM_FILE))]
            .into_iter()
            .flatten()
        {
            match std::fs::read_to_string(&path) {
                Ok(text) => return Self::from_toml(&text, &path.display().to_string()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Read { path, source }),
            }
        }
        Ok(Self::default())
    }

    /// Parses `text`, read from `origin`, over the default configuration: keys it leaves out keep
    /// their default value, except that a colour it lists under one operation leaves the default
    /// lists of the others.
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, Error> {
        let overrides: Overrides = toml::from_str(text).map_err(|source| Error::Parse {
            origin: origin.to_string(),
            source,
        })?;
        let mut config = Self::default();
        let stroke = &mut config.stroke;
        replace_lists(
            [&mut stroke.cut, &mut stroke.score, &mut stroke.ignore],
            [
                overrides.stroke.cut,
                overrides.stroke.score,
                overrides.stroke.ignore,
            ],
        );
        stroke.other = overrides.stroke.other.unwrap_or(stroke.other);
        let fill = &mut config.fill;
        replace_lists(
            [&mut fill.engrave, &mut fill.ignore],
            [overrides.fill.engrave, overrides.fill.ignore],
        );
        fill.other = overrides.fill.other.unwrap_or(fill.other);
        config.check()?;
        Ok(config)
    }

    pub fn stroke_operation(&self, paint: &Paint) -> StrokeOperation {
        let Paint::Color(colour) = paint else {
            return self.stroke.other;
        };
        let rules = &self.stroke;
        let listed = [
            Rule {
                colours: &rules.cut,
                operation: StrokeOperation::Cut,
            },
            Rule {
                colours: &rules.score,
                operation: StrokeOperation::Score,
            },
            Rule {
                colours: &rules.ignore,
                operation: StrokeOperation::Ignore,
            },
        ];
        operation_of(Colour(*colour), &listed, rules.other)
    }

    pub fn fill_operation(&self, paint: &Paint) -> FillOperation {
        let Paint::Color(colour) = paint else {
            return self.fill.other;
        };
        let rules = &self.fill;
        let listed = [
            Rule {
                colours: &rules.engrave,
                operation: FillOperation::Engrave,
            },
            Rule {
                colours: &rules.ignore,
                operation: FillOperation::Ignore,
            },
        ];
        operation_of(Colour(*colour), &listed, rules.other)
    }

    fn check(&self) -> Result<(), Error> {
        let stroke = [
            self.stroke.cut.as_slice(),
            &self.stroke.score,
            &self.stroke.ignore,
        ];
        let fill = [self.fill.engrave.as_slice(), &self.fill.ignore];
        check_disjoint("stroke", &stroke)?;
        check_disjoint("fill", &fill)
    }
}

/// The colours that map to one operation.
struct Rule<'a, Operation> {
    colours: &'a [Colour],
    operation: Operation,
}

/// The operation of the first rule listing `colour`, or else `other`.
fn operation_of<Operation: Copy>(
    colour: Colour,
    rules: &[Rule<Operation>],
    other: Operation,
) -> Operation {
    rules
        .iter()
        .find(|rule| rule.colours.contains(&colour))
        .map_or(other, |rule| rule.operation)
}

fn check_disjoint(section: &'static str, lists: &[&[Colour]]) -> Result<(), Error> {
    for (i, list) in lists.iter().enumerate() {
        let mut later = lists[i + 1..].iter().flat_map(|other| other.iter());
        if let Some(colour) = later.find(|colour| list.contains(colour)) {
            return Err(Error::Ambiguous {
                section,
                colour: *colour,
            });
        }
    }
    Ok(())
}

/// Replaces each list that has a replacement. The colours of the replacements leave the lists
/// that have none, so that listing a colour under another operation moves it there.
fn replace_lists<const N: usize>(
    lists: [&mut Vec<Colour>; N],
    replacements: [Option<Vec<Colour>>; N],
) {
    let moved: Vec<Colour> = replacements.iter().flatten().flatten().copied().collect();
    for (list, replacement) in lists.into_iter().zip(replacements) {
        match replacement {
            Some(colours) => *list = colours,
            None => list.retain(|colour| !moved.contains(colour)),
        }
    }
}

fn read(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.to_path_buf(),
        source,
    })
}

fn user_file() -> Option<PathBuf> {
    // The base directory specification says to ignore relative paths.
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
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
    fn listing_a_colour_moves_it() {
        let config =
            Config::from_toml("[stroke]\ncut = [\"#ff0000\", \"#0000ff\"]\n", "test").unwrap();
        assert_eq!(
            config.stroke_operation(&colour(0, 0, 0xff)),
            StrokeOperation::Cut
        );
        assert_eq!(
            config.stroke_operation(&colour(0, 0xa0, 0)),
            StrokeOperation::Cut,
            "other strokes still cut"
        );
    }

    #[test]
    fn invalid_files_are_errors() {
        let errors = [
            "[stroke]\nscore = [\"#+f0000\"]\n",
            "[stroke]\ncut = [\"#ff0000\"]\nscore = [\"#ff0000\"]\n",
            "[stroke]\nscore = [\"blue\"]\n",
            "[stroke]\nscroe = [\"#0000ff\"]\n",
            "[stroke]\nother = \"engrave\"\n",
        ];
        for text in errors {
            assert!(Config::from_toml(text, "test").is_err(), "{text}");
        }
    }
}
