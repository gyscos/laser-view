//! Thickness of the sheet a laser SVG is cut from.

use std::path::Path;

/// Attribute of the root `<svg>` element giving the sheet thickness in millimetres.
pub const ATTRIBUTE: &str = "data-laser-thickness";
/// Thickness of sheets that state none, in millimetres (1/8 in plywood).
pub const DEFAULT_MM: f32 = 3.0;
/// Largest thickness the attribute may give, in millimetres: far above what a laser cuts.
const MAX_ATTRIBUTE_MM: f32 = 100.0;
/// Largest thickness read from a file name, in millimetres: a larger size at the end of a name is
/// the size of a part rather than of the sheet.
const MAX_NAME_MM: f32 = 25.0;

const MM_PER_INCH: f32 = 25.4;
/// Units of a size in a file name, with their length in millimetres.
const NAME_UNITS: [Unit; 2] = [
    Unit {
        suffix: "mm",
        mm: 1.0,
    },
    Unit {
        suffix: "in",
        mm: MM_PER_INCH,
    },
];

struct Unit {
    suffix: &'static str,
    mm: f32,
}

/// Where the thickness of a sheet came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Thickness {
    Attribute { mm: f32 },
    FileName { mm: f32 },
    Default,
}

#[derive(Debug)]
pub enum Error {
    /// The thickness attribute is not a number of millimetres in range.
    Attribute { value: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Attribute { value } => write!(
                f,
                "invalid {ATTRIBUTE} {value:?}: expected a number of millimetres above 0 and up \
                 to {MAX_ATTRIBUTE_MM}"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl Thickness {
    /// Reads the thickness from the attribute of the `svg` root element, then from a size such as
    /// `5.4mm` or `0.125in` at the end of the name of the file at `path`.
    pub fn of_file(path: &Path, svg: roxmltree::Node) -> Result<Self, Error> {
        if let Some(value) = svg.attribute(ATTRIBUTE) {
            let mm = value
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|mm| *mm > 0.0 && *mm <= MAX_ATTRIBUTE_MM)
                .ok_or_else(|| Error::Attribute {
                    value: value.to_string(),
                })?;
            return Ok(Self::Attribute { mm });
        }
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(mm) = from_name(&file_name) {
            return Ok(Self::FileName { mm });
        }
        Ok(Self::Default)
    }

    pub fn mm(self) -> f32 {
        match self {
            Self::Attribute { mm } | Self::FileName { mm } => mm,
            Self::Default => DEFAULT_MM,
        }
    }
}

/// The size, such as `5.4mm` or `0.125 in`, that ends a file name before its `.laser.svg` or
/// `.svg` extension, in millimetres.
fn from_name(file_name: &str) -> Option<f32> {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".svg").unwrap_or(&lower);
    let stem = stem.strip_suffix(".laser").unwrap_or(stem);
    for unit in &NAME_UNITS {
        let Some(number) = stem.strip_suffix(unit.suffix) else {
            continue;
        };
        let number = number.trim_end_matches(' ');
        let digits_start = number
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_digit() || *c == '.' || *c == ','))
            .map_or(0, |(index, c)| index + c.len_utf8());
        // `300x5mm` is the size of a part.
        let is_part_size = number[..digits_start]
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '×');
        if is_part_size {
            return None;
        }
        // A decimal comma, as in `3,5mm`, is a decimal point.
        let digits = number[digits_start..].replace(',', ".");
        let mm = digits.parse::<f32>().ok()? * unit.mm;
        return (mm > 0.0 && mm <= MAX_NAME_MM).then_some(mm);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of_file(file_name: &str, svg: &str) -> Result<Thickness, Error> {
        let document = roxmltree::Document::parse(svg).unwrap();
        Thickness::of_file(Path::new(file_name), document.root_element())
    }

    #[test]
    fn sizes_in_file_names() {
        assert_eq!(from_name("drawer right holed 5.4mm.svg"), Some(5.4));
        assert_eq!(
            from_name("CleverShelf_0.125in.laser.svg"),
            Some(0.125 * MM_PER_INCH)
        );
        assert_eq!(from_name("panel 6 mm.laser.svg"), Some(6.0));
        assert_eq!(from_name("box 3,5mm.laser.svg"), Some(3.5));
        assert_eq!(from_name("foam insert.svg"), None);
        assert_eq!(from_name("main.laser.svg"), None);
        assert_eq!(from_name("board4_U1_U2.laser.svg"), None);
    }

    #[test]
    fn part_sizes_in_file_names_are_not_thicknesses() {
        assert_eq!(from_name("coaster 4 in walnut.laser.svg"), None);
        assert_eq!(from_name("shelf 1-8in.laser.svg"), None);
        assert_eq!(from_name("panel 300x200mm.laser.svg"), None);
        assert_eq!(from_name("panel 300x5mm.laser.svg"), None);
        assert_eq!(from_name("cabin.laser.svg"), None);
        assert_eq!(from_name("plaque 200×5mm.laser.svg"), None);
        assert_eq!(from_name("box é3mm.svg"), None);
        assert_eq!(from_name("étagère–3mm.laser.svg"), Some(3.0));
    }

    #[test]
    fn attribute_wins_over_file_name() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" data-laser-thickness="5.1"/>"#;
        let thickness = of_file("box 3mm.laser.svg", svg).unwrap();
        assert_eq!(thickness, Thickness::Attribute { mm: 5.1 });
    }

    #[test]
    fn invalid_attributes_are_errors() {
        for value in ["5.1mm", "0", "-3", "inf", "1e40", "1e30", "NaN", ""] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" data-laser-thickness="{value}"/>"#
            );
            assert!(of_file("box.laser.svg", &svg).is_err(), "{value}");
        }
    }

    #[test]
    fn default_without_hints() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
        let thickness = of_file("box.laser.svg", svg).unwrap();
        assert_eq!(thickness, Thickness::Default);
        assert_eq!(thickness.mm(), DEFAULT_MM);
    }
}
