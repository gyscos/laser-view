//! Attributes of the root `<svg>` element that describe the sheet.

use crate::{palette, thickness};

/// Prefix of the attributes that describe the sheet.
const PREFIX: &str = "data-laser-";

/// An attribute with the prefix of those that describe the sheet but none of their names, such as
/// a misspelled one.
#[derive(Debug)]
pub struct Unknown {
    name: String,
}

impl std::fmt::Display for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let known: Vec<&str> = known().collect();
        write!(
            f,
            "unknown attribute {}: expected one of {}",
            self.name,
            known.join(", ")
        )
    }
}

impl std::error::Error for Unknown {}

/// Checks that the `svg` root element has no unknown attribute that describes the sheet.
pub fn check(svg: roxmltree::Node) -> Result<(), Unknown> {
    let unknown = svg
        .attributes()
        .filter(|attribute| attribute.namespace().is_none())
        .map(|attribute| attribute.name())
        .find(|name| name.starts_with(PREFIX) && !known().any(|known| known == *name));
    match unknown {
        Some(name) => Err(Unknown {
            name: name.to_string(),
        }),
        None => Ok(()),
    }
}

fn known() -> impl Iterator<Item = &'static str> {
    std::iter::once(thickness::ATTRIBUTE).chain(palette::ATTRIBUTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_svg(attributes: &str) -> Result<(), Unknown> {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}/>"#);
        check(roxmltree::Document::parse(&svg).unwrap().root_element())
    }

    #[test]
    fn known_attributes_pass() {
        let attributes = r##"data-laser-thickness="3" data-laser-edge-colour="#fff" id="a""##;
        assert!(check_svg(attributes).is_ok());
    }

    #[test]
    fn misspelled_attributes_are_errors() {
        assert!(check_svg(r##"data-laser-material-color="#fff""##).is_err());
    }

    #[test]
    fn attributes_of_other_namespaces_are_not_checked() {
        assert!(check_svg(r#"xmlns:x="urn:x" x:data-laser-foo="1""#).is_ok());
    }
}
