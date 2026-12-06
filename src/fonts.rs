//! System fonts for the text of SVGs.

use usvg::fontdb::{Database, Family, Query};

/// Installed families tried, in order, for a generic family that does not resolve.
const SANS_SERIF: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "Liberation Sans",
    "Adwaita Sans",
    "Cantarell",
];
const SERIF: &[&str] = &["Noto Serif", "DejaVu Serif", "Liberation Serif"];
const MONOSPACE: &[&str] = &[
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Adwaita Mono",
];

/// Fonts installed on the system, with every generic family (`sans-serif`, ...) mapped to one of
/// them.
pub fn system() -> Database {
    let mut database = Database::new();
    database.load_system_fonts();
    // Generic families come from fontconfig's configuration in /etc/fonts. Where it cannot be read,
    // as in GNOME's thumbnailer sandbox, they keep defaults such as Arial that may not be installed,
    // and text in them would be dropped.
    let generics = [
        Generic {
            family: Family::SansSerif,
            preferred: SANS_SERIF,
            set: Database::set_sans_serif_family,
        },
        Generic {
            family: Family::Serif,
            preferred: SERIF,
            set: Database::set_serif_family,
        },
        Generic {
            family: Family::Monospace,
            preferred: MONOSPACE,
            set: Database::set_monospace_family,
        },
        Generic {
            family: Family::Cursive,
            preferred: SANS_SERIF,
            set: Database::set_cursive_family,
        },
        Generic {
            family: Family::Fantasy,
            preferred: SANS_SERIF,
            set: Database::set_fantasy_family,
        },
    ];
    for generic in generics {
        if is_installed(&database, generic.family) {
            continue;
        }
        if let Some(name) = first_installed(&database, generic.preferred) {
            (generic.set)(&mut database, name);
        }
    }
    database
}

/// A generic family, the families it falls back to, and its setter.
struct Generic {
    family: Family<'static>,
    preferred: &'static [&'static str],
    set: fn(&mut Database, String),
}

fn is_installed(database: &Database, family: Family) -> bool {
    database
        .query(&Query {
            families: &[family],
            ..Query::default()
        })
        .is_some()
}

/// The first of `preferred` that is installed, or else any installed family.
fn first_installed(database: &Database, preferred: &[&str]) -> Option<String> {
    let installed = preferred
        .iter()
        .find(|name| is_installed(database, Family::Name(name)));
    let any = || {
        database
            .faces()
            .find_map(|face| face.families.first())
            .map(|(name, _)| name.clone())
    };
    installed.map(|name| name.to_string()).or_else(any)
}
