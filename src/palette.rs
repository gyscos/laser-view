//! Colours of the sheet and of the marks the laser leaves on it.

use crate::colour::{self, Colour};

/// Attributes of the root `<svg>` element that set each colour.
const MATERIAL_ATTRIBUTE: &str = "data-laser-material-colour";
const EDGE_ATTRIBUTE: &str = "data-laser-edge-colour";
const ENGRAVE_ATTRIBUTE: &str = "data-laser-engrave-colour";
const SCORE_ATTRIBUTE: &str = "data-laser-score-colour";
const SLIT_ATTRIBUTE: &str = "data-laser-slit-colour";
pub const ATTRIBUTES: [&str; 5] = [
    MATERIAL_ATTRIBUTE,
    EDGE_ATTRIBUTE,
    ENGRAVE_ATTRIBUTE,
    SCORE_ATTRIBUTE,
    SLIT_ATTRIBUTE,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// The top face of the sheet.
    pub material: Colour,
    /// The cut edges, before shading: charred on wood.
    pub edge: Colour,
    pub engrave: Colour,
    pub score: Colour,
    /// Cuts that leave no hole (slits, living hinges), and cuts on a board.
    pub slit: Colour,
}

/// A colour attribute that is not a colour.
#[derive(Debug)]
pub struct Error {
    attribute: &'static str,
    source: colour::ParseError,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid {}: {}", self.attribute, self.source)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl Palette {
    /// Plywood, with charred edges and burnt engraves and scores.
    pub const WOOD: Self = Self {
        material: Colour::rgb(0xdc, 0xb6, 0x8a),
        edge: Colour::rgb(0x6a, 0x45, 0x2a),
        engrave: Colour::rgb(0x7a, 0x52, 0x33),
        score: Colour::rgb(0x4a, 0x2f, 0x1c),
        slit: Colour::rgb(0x2e, 0x1d, 0x12),
    };

    /// This palette with the colours that attributes of the `svg` root element set, such as
    /// `data-laser-material-colour="#222226"`.
    pub fn with_attributes(self, svg: roxmltree::Node) -> Result<Self, Error> {
        Ok(Self {
            material: attribute(svg, MATERIAL_ATTRIBUTE)?.unwrap_or(self.material),
            edge: attribute(svg, EDGE_ATTRIBUTE)?.unwrap_or(self.edge),
            engrave: attribute(svg, ENGRAVE_ATTRIBUTE)?.unwrap_or(self.engrave),
            score: attribute(svg, SCORE_ATTRIBUTE)?.unwrap_or(self.score),
            slit: attribute(svg, SLIT_ATTRIBUTE)?.unwrap_or(self.slit),
        })
    }
}

/// The colour of the `svg` element's `attribute`, if it has one.
fn attribute(svg: roxmltree::Node, attribute: &'static str) -> Result<Option<Colour>, Error> {
    svg.attribute(attribute)
        .map(|value| value.trim().parse())
        .transpose()
        .map_err(|source| Error { attribute, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_attributes(palette: Palette, attributes: &str) -> Result<Palette, Error> {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}/>"#);
        let document = roxmltree::Document::parse(&svg).unwrap();
        palette.with_attributes(document.root_element())
    }

    #[test]
    fn attributes_set_their_colours_only() {
        let palette = with_attributes(
            Palette::WOOD,
            r##"data-laser-material-colour="#222226" data-laser-slit-colour=" #fff ""##,
        )
        .unwrap();
        assert_eq!(
            palette,
            Palette {
                material: Colour::rgb(0x22, 0x22, 0x26),
                slit: Colour::rgb(0xff, 0xff, 0xff),
                ..Palette::WOOD
            }
        );
    }

    #[test]
    fn no_attributes_keep_the_palette() {
        assert_eq!(
            with_attributes(Palette::WOOD, r#"data-laser-thickness="3""#).unwrap(),
            Palette::WOOD
        );
    }

    #[test]
    fn invalid_attributes_are_errors() {
        for attribute in [
            r#"data-laser-edge-colour="black""#,
            r#"data-laser-score-colour="""#,
            r##"data-laser-engrave-colour="#12345""##,
        ] {
            assert!(
                with_attributes(Palette::WOOD, attribute).is_err(),
                "{attribute}"
            );
        }
    }
}
