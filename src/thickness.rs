//! Thickness of the sheet a laser SVG is cut from.

use std::path::Path;

/// Attribute of the root `<svg>` element giving the sheet thickness in millimetres.
pub const ATTRIBUTE: &str = "data-laser-thickness";
/// Thickness of sheets that state none, in millimetres (1/8 in plywood).
pub const DEFAULT_MM: f32 = 3.0;

const MM_PER_INCH: f32 = 25.4;

/// Where the thickness of a sheet came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Thickness {
    Attribute { mm: f32 },
    FileName { mm: f32 },
    Default,
}

impl Thickness {
    /// Reads the thickness from the root attribute of the SVG `document`, then from a size such
    /// as `5.4mm` or `0.125in` in the name of the file at `path`.
    pub fn of_file(path: &Path, document: &[u8]) -> Self {
        if let Some(mm) = from_attribute(document) {
            return Self::Attribute { mm };
        }
        let stem = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if let Some(mm) = from_name(stem) {
            return Self::FileName { mm };
        }
        Self::Default
    }

    pub fn mm(self) -> f32 {
        match self {
            Self::Attribute { mm } | Self::FileName { mm } => mm,
            Self::Default => DEFAULT_MM,
        }
    }
}

fn from_attribute(document: &[u8]) -> Option<f32> {
    let text = std::str::from_utf8(document).ok()?;
    let document = roxmltree::Document::parse(text).ok()?;
    let value = document.root_element().attribute(ATTRIBUTE)?;
    value.trim().parse().ok().filter(|mm: &f32| *mm > 0.0)
}

/// The last size in a file name, such as `5.4mm` or `0.125 in`, in millimetres.
fn from_name(name: &str) -> Option<f32> {
    let lower = name.to_ascii_lowercase();
    let mut last: Option<Size> = None;
    for (unit, mm_per_unit) in [("mm", 1.0), ("in", MM_PER_INCH)] {
        for (start, _) in lower.match_indices(unit) {
            let next = lower[start + unit.len()..].chars().next();
            if next.is_some_and(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            let Some(value) = trailing_number(lower[..start].trim_end_matches(' ')) else {
                continue;
            };
            if value > 0.0 && last.as_ref().is_none_or(|size| size.start < start) {
                last = Some(Size {
                    start,
                    mm: value * mm_per_unit,
                });
            }
        }
    }
    last.map(|size| size.mm)
}

/// A size found in a file name.
struct Size {
    /// Byte offset of its unit.
    start: usize,
    mm: f32,
}

fn trailing_number(text: &str) -> Option<f32> {
    let digits_start = text
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map_or(0, |i| i + 1);
    text[digits_start..].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_in_file_names() {
        assert_eq!(from_name("drawer right holed 5.4mm.svg"), Some(5.4));
        assert_eq!(
            from_name("CleverShelf_0.125in.laser.svg"),
            Some(0.125 * MM_PER_INCH)
        );
        assert_eq!(from_name("panel 6 mm.laser.svg"), Some(6.0));
        assert_eq!(from_name("foam insert.svg"), None);
        assert_eq!(from_name("main.laser.svg"), None);
        assert_eq!(from_name("board4_U1_U2.laser.svg"), None);
    }

    #[test]
    fn attribute_wins_over_file_name() {
        let document = br#"<svg xmlns="http://www.w3.org/2000/svg" data-laser-thickness="5.1"/>"#;
        let thickness = Thickness::of_file(Path::new("box 3mm.laser.svg"), document);
        assert_eq!(thickness, Thickness::Attribute { mm: 5.1 });
    }

    #[test]
    fn default_without_hints() {
        let document = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
        let thickness = Thickness::of_file(Path::new("box.laser.svg"), document);
        assert_eq!(thickness, Thickness::Default);
        assert_eq!(thickness.mm(), DEFAULT_MM);
    }
}
