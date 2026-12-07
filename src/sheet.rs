//! Laser operations read from an SVG, classified by colour.

use tiny_skia::{FillRule, Path, PathBuilder, PathSegment, Point, Rect};
use usvg::Node;

use crate::config::{Config, FillOperation, StrokeOperation};

/// Largest length of the chords that replace a curve, in SVG pixels.
const FLATTEN_STEP_PX: f32 = 2.0;
/// Most chords a single curve segment is split into.
const MAX_CHORDS_PER_CURVE: f32 = 64.0;
/// Distance under which the ends of a subpath count as joined, in SVG pixels.
const CLOSE_TOLERANCE_PX: f32 = 0.05;

/// A chain of points in SVG pixels; a closed one does not repeat its first point.
pub type Polyline = Vec<Point>;

/// A filled region engraved by the laser.
pub struct Engrave {
    /// Outline in SVG pixels.
    pub path: Path,
    pub rule: FillRule,
}

/// Everything the laser does to a sheet, in SVG pixels (96 per inch).
#[derive(Default)]
pub struct Sheet {
    /// Closed cuts: the material is their even-odd interior.
    pub contours: Vec<Polyline>,
    /// Cuts that do not close, such as living hinge slits.
    pub slits: Vec<Polyline>,
    pub scores: Vec<Subpath>,
    pub engraves: Vec<Engrave>,
}

/// One stroked chain of points, such as a score line or a frame.
pub struct Subpath {
    pub points: Polyline,
    pub is_closed: bool,
}

impl Sheet {
    pub fn from_tree(tree: &usvg::Tree, config: &Config) -> Self {
        let mut sheet = Self::default();
        sheet.add_group(tree.root(), config);
        sheet
    }

    /// Bounds of every operation; `None` for a sheet with nothing to cut, score or engrave.
    pub fn bounds(&self) -> Option<Rect> {
        let points = self
            .contours
            .iter()
            .chain(&self.slits)
            .chain(self.scores.iter().map(|score| &score.points))
            .flatten();
        let point_bounds = Rect::from_points(&points.copied().collect::<Vec<_>>());
        self.engraves
            .iter()
            .map(|engrave| engrave.path.bounds())
            .chain(point_bounds)
            .reduce(|a, b| union(&a, &b))
    }

    fn add_group(&mut self, group: &usvg::Group, config: &Config) {
        for node in group.children() {
            match node {
                Node::Group(group) => self.add_group(group, config),
                Node::Path(path) => self.add_path(path, config),
                // Laser software such as the Glowforge's cuts only paths: text must be converted
                // to paths first, or it is left out.
                Node::Text(_) | Node::Image(_) => {}
            }
        }
    }

    fn add_path(&mut self, path: &usvg::Path, config: &Config) {
        if !path.is_visible() {
            return;
        }
        let Some(data) = path.data().clone().transform(path.abs_transform()) else {
            return;
        };
        if let Some(fill) = path.fill()
            && config.fill_operation(fill.paint()) == FillOperation::Engrave
        {
            let rule = match fill.rule() {
                usvg::FillRule::NonZero => FillRule::Winding,
                usvg::FillRule::EvenOdd => FillRule::EvenOdd,
            };
            self.engraves.push(Engrave {
                path: data.clone(),
                rule,
            });
        }
        let Some(stroke) = path.stroke() else {
            return;
        };
        let operation = config.stroke_operation(stroke.paint());
        for subpath in flatten(&data) {
            match operation {
                StrokeOperation::Cut if subpath.is_closed => self.contours.push(subpath.points),
                StrokeOperation::Cut => self.slits.push(subpath.points),
                StrokeOperation::Score => self.scores.push(subpath),
                StrokeOperation::Ignore => {}
            }
        }
    }
}

fn union(a: &Rect, b: &Rect) -> Rect {
    Rect::from_ltrb(
        a.left().min(b.left()),
        a.top().min(b.top()),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
    .expect("the union of two valid rectangles is valid")
}

/// Splits a path into polylines, replacing curves with chords.
fn flatten(path: &Path) -> Vec<Subpath> {
    let mut subpaths = Vec::new();
    let mut points: Polyline = Vec::new();
    for segment in path.segments() {
        let last = points.last().copied();
        match (segment, last) {
            (PathSegment::MoveTo(p), _) => {
                finish(&mut subpaths, std::mem::take(&mut points), false);
                points.push(p);
            }
            (PathSegment::LineTo(p), _) => points.push(p),
            (PathSegment::QuadTo(c, p), Some(start)) => {
                let chords = chord_count(&[start, c, p]);
                points.extend((1..=chords).map(|i| quad(start, c, p, i as f32 / chords as f32)));
            }
            (PathSegment::CubicTo(c1, c2, p), Some(start)) => {
                let chords = chord_count(&[start, c1, c2, p]);
                points.extend(
                    (1..=chords).map(|i| cubic(start, c1, c2, p, i as f32 / chords as f32)),
                );
            }
            (PathSegment::Close, _) => {
                let start = points.first().copied();
                finish(&mut subpaths, std::mem::take(&mut points), true);
                points.extend(start);
            }
            (PathSegment::QuadTo(..) | PathSegment::CubicTo(..), None) => {}
        }
    }
    finish(&mut subpaths, points, false);
    subpaths
}

fn finish(subpaths: &mut Vec<Subpath>, mut points: Polyline, is_closed: bool) {
    if points.len() < 2 {
        return;
    }
    let ends_meet = points[0].distance(points[points.len() - 1]) < CLOSE_TOLERANCE_PX;
    if ends_meet {
        points.pop();
    }
    subpaths.push(Subpath {
        points,
        is_closed: is_closed || ends_meet,
    });
}

/// Number of chords for a curve, from the length of its control polygon.
fn chord_count(controls: &[Point]) -> usize {
    let length: f32 = controls
        .windows(2)
        .map(|pair| pair[0].distance(pair[1]))
        .sum();
    (length / FLATTEN_STEP_PX)
        .ceil()
        .clamp(1.0, MAX_CHORDS_PER_CURVE) as usize
}

fn quad(p0: Point, p1: Point, p2: Point, t: f32) -> Point {
    let s = 1.0 - t;
    weighted(&[p0, p1, p2], &[s * s, 2.0 * s * t, t * t])
}

fn cubic(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let s = 1.0 - t;
    weighted(
        &[p0, p1, p2, p3],
        &[s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t],
    )
}

fn weighted(points: &[Point], weights: &[f32]) -> Point {
    let (x, y) = points
        .iter()
        .zip(weights)
        .fold((0.0, 0.0), |(x, y), (point, weight)| {
            (x + point.x * weight, y + point.y * weight)
        });
    Point::from_xy(x, y)
}

/// Builds one path out of closed polylines.
pub fn polygon_path(polylines: &[Polyline]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for points in polylines {
        append(&mut builder, points);
        builder.close();
    }
    builder.finish()
}

/// Builds one path out of open polylines.
pub fn polyline_path(polylines: &[Polyline]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for points in polylines {
        append(&mut builder, points);
    }
    builder.finish()
}

/// Builds one path out of subpaths, closing those that are closed.
pub fn subpath_path(subpaths: &[Subpath]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for subpath in subpaths {
        append(&mut builder, &subpath.points);
        if subpath.is_closed {
            builder.close();
        }
    }
    builder.finish()
}

/// Adds the points to the builder as a new subpath of straight segments.
fn append(builder: &mut PathBuilder, points: &[Point]) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    builder.move_to(first.x, first.y);
    for point in rest {
        builder.line_to(point.x, point.y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::PX_PER_MM;

    fn sheet(svg: &str) -> Sheet {
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        Sheet::from_tree(&tree, &Config::default())
    }

    #[test]
    fn colours_follow_the_standard() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm" viewBox="0 0 100 50">
            <rect x="0" y="0" width="100" height="50" fill="none" stroke="#b0b0b0" stroke-width="0.1"/>
            <rect x="10" y="10" width="80" height="30" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <circle cx="20" cy="25" r="3" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M30 20 H70" fill="none" stroke="#0000ff" stroke-width="0.1"/>
            <path d="M75 15 V35" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <rect x="40" y="25" width="10" height="5" fill="#000000"/>
        </svg>"##;
        let sheet = sheet(svg);
        assert_eq!(sheet.contours.len(), 2);
        assert_eq!(sheet.slits.len(), 1);
        assert_eq!(sheet.scores.len(), 1);
        assert_eq!(sheet.engraves.len(), 1);
    }

    #[test]
    fn text_is_ignored() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm" viewBox="0 0 100 50">
            <rect x="10" y="10" width="80" height="30" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <text x="20" y="25" font-size="5" fill="none" stroke="#0000ff" stroke-width="0.1">LABEL</text>
            <text x="20" y="35" font-size="5" fill="#000000">ENGRAVED</text>
        </svg>"##;
        let sheet = sheet(svg);
        assert_eq!(sheet.contours.len(), 1);
        assert!(sheet.scores.is_empty());
        assert!(sheet.engraves.is_empty());
    }

    #[test]
    fn closed_scores_keep_their_closing_segment() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm" viewBox="0 0 100 50">
            <path d="M20 10 H80 V40 H20 Z" fill="none" stroke="#0000ff" stroke-width="0.1"/>
        </svg>"##;
        let sheet = sheet(svg);
        let [frame] = sheet.scores.as_slice() else {
            panic!("expected one score")
        };
        assert!(frame.is_closed);
        let path = subpath_path(&sheet.scores).unwrap();
        let closes = path
            .segments()
            .filter(|segment| *segment == PathSegment::Close)
            .count();
        assert_eq!(closes, 1);
    }

    #[test]
    fn coordinates_are_in_svg_pixels() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm" viewBox="0 0 100 50">
            <g transform="translate(10,0)">
                <path d="M0 10 H25.4 V20 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            </g>
        </svg>"##;
        let bounds = sheet(svg).bounds().unwrap();
        assert!(
            (bounds.left() - 10.0 * PX_PER_MM).abs() < 1e-3,
            "{bounds:?}"
        );
        assert!((bounds.width() - 96.0).abs() < 1e-3, "{bounds:?}");
    }

    #[test]
    fn curves_become_closed_contours() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
            <circle cx="50" cy="50" r="40" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        </svg>"##;
        let sheet = sheet(svg);
        let [circle] = sheet.contours.as_slice() else {
            panic!("expected one contour")
        };
        assert!(circle.len() > 16);
        let centre = Point::from_xy(50.0 * PX_PER_MM, 50.0 * PX_PER_MM);
        let radius = 40.0 * PX_PER_MM;
        for point in circle {
            assert!((point.distance(centre) - radius).abs() < 0.5, "{point:?}");
        }
    }
}
