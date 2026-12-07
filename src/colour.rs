//! Colours written `#rrggbb` or `#rgb`, as in SVG.

use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Colour {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Colour {
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }

    /// This colour with each channel multiplied by `factor`, between 0 and 1.
    pub fn darkened(self, factor: f32) -> Self {
        let channel = |value: u8| (value as f32 * factor).round() as u8;
        Self::rgb(channel(self.red), channel(self.green), channel(self.blue))
    }
}

impl From<usvg::Color> for Colour {
    fn from(colour: usvg::Color) -> Self {
        Self::rgb(colour.red, colour.green, colour.blue)
    }
}

/// Text that is not a colour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    text: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = &self.text;
        write!(
            f,
            "{text:?} is not a colour: expected \"#rrggbb\" or \"#rgb\""
        )
    }
}

impl std::error::Error for ParseError {}

impl FromStr for Colour {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || ParseError {
            text: text.to_string(),
        };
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
        Ok(Self::rgb(channel(0)?, channel(2)?, channel(4)?))
    }
}

impl TryFrom<String> for Colour {
    type Error = ParseError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl fmt::Display for Colour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { red, green, blue } = self;
        write!(f, "#{red:02x}{green:02x}{blue:02x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_long_and_short_forms() {
        assert_eq!("#1a2B3c".parse(), Ok(Colour::rgb(0x1a, 0x2b, 0x3c)));
        assert_eq!("#abc".parse(), Ok(Colour::rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(Colour::rgb(0x1a, 0x2b, 0x3c).to_string(), "#1a2b3c");
    }

    #[test]
    fn rejects_other_forms() {
        for text in ["1a2b3c", "#1a2b3", "#+f0000", "blue", "#ééé", ""] {
            assert!(text.parse::<Colour>().is_err(), "{text}");
        }
    }
}
