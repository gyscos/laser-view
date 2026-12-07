//! Laser operations read from an SVG, classified by colour.

use tiny_skia::{FillRule, Path, PathBuilder, PathSegment, PathSegmentsIter, Point, Rect};
use usvg::Node;

use crate::config::{Config, FillOperation, StrokeOperation};
use crate::cuts::{self, Cuts, Segment};

/// SVG user units per millimetre, as usvg resolves `mm` lengths (96 dpi).
pub const PX_PER_MM: f32 = 96.0 / 25.4;

/// Largest length of the chords that replace a curve, in SVG pixels.
const FLATTEN_STEP_PX: f32 = 2.0;
/// Most chords a single curve segment is split into.
const MAX_CHORDS_PER_CURVE: usize = 64;
/// Most points in a sheet, counting cuts and scores after flattening and engrave outlines. It
/// bounds the time and memory a render takes: real sheets have a few tens of thousands.
const MAX_POINTS: usize = 200_000;
/// Farthest a point may lie from the SVG origin along either axis, in SVG pixels (about 260 m).
const MAX_COORDINATE_PX: f32 = 1e6;

/// A chain of points in SVG pixels; a closed one does not repeat its first point.
pub type Polyline = Vec<Point>;

/// A filled region engraved by the laser.
pub struct Engrave {
    /// Outline in SVG pixels.
    pub path: Path,
    pub rule: FillRule,
}

/// Whether the last point of a polyline connects back to its first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closure {
    Open,
    Closed,
}

/// One stroked chain of points, such as a score line or a frame.
pub struct Subpath {
    pub points: Polyline,
    pub closure: Closure,
}

/// Everything the laser does to a sheet, in SVG pixels (96 per inch).
#[derive(Default)]
pub struct Sheet {
    /// Loops whose non-zero winding interior is the material.
    pub material: Vec<Polyline>,
    /// Cut edges with material on one side only, where walls stand.
    pub walls: Vec<Segment>,
    /// Cut lines through the material, such as living hinge slits, and lines that enclose nothing.
    pub slits: Vec<Segment>,
    /// Every cut edge.
    pub cut_edges: Vec<Segment>,
    pub scores: Vec<Subpath>,
    pub engraves: Vec<Engrave>,
}

#[derive(Debug)]
pub enum Error {
    TooManyPoints {
        max_points: usize,
    },
    /// Joining the cuts was given up.
    TooComplex(cuts::TooComplex),
    /// A path has coordinates that are not finite or too far out once transformed.
    Coordinates,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyPoints { max_points } => {
                write!(f, "the drawing has more than {max_points} points")
            }
            Self::TooComplex(reason) => write!(f, "{reason}"),
            Self::Coordinates => write!(f, "a path has coordinates out of range"),
        }
    }
}

impl std::error::Error for Error {}

/// Operations as read from the SVG, before cuts are joined.
#[derive(Default)]
struct Marks {
    cuts: Cuts,
    scores: Vec<Subpath>,
    engraves: Vec<Engrave>,
    point_count: usize,
}

impl Sheet {
    pub fn from_tree(tree: &usvg::Tree, config: &Config) -> Result<Self, Error> {
        let mut marks = Marks::default();
        marks.add_group(tree.root(), config)?;
        let cuts = marks.cuts.join().map_err(Error::TooComplex)?;
        Ok(Self {
            material: cuts.material,
            walls: cuts.walls,
            slits: cuts.slits,
            cut_edges: cuts.edges,
            scores: marks.scores,
            engraves: marks.engraves,
        })
    }

    /// Bounds of every operation; `None` for a sheet with nothing to cut, score or engrave.
    pub fn bounds(&self) -> Option<Rect> {
        let lines = self
            .cut_edges
            .iter()
            .flatten()
            .chain(self.scores.iter().flat_map(|score| &score.points));
        let point_bounds = point_bounds(lines);
        self.engraves
            .iter()
            .map(|engrave| engrave.path.bounds())
            .chain(point_bounds)
            .reduce(union)
    }
}

impl Marks {
    fn add_group(&mut self, group: &usvg::Group, config: &Config) -> Result<(), Error> {
        for node in group.children() {
            match node {
                Node::Group(group) => self.add_group(group, config)?,
                Node::Path(path) => self.add_path(path, config)?,
                // Laser software such as the Glowforge's cuts only paths: text must be converted
                // to paths first, or it is left out. Images are left out too.
                Node::Text(_) | Node::Image(_) => {}
            }
        }
        Ok(())
    }

    fn add_path(&mut self, path: &usvg::Path, config: &Config) -> Result<(), Error> {
        if !path.is_visible() {
            return Ok(());
        }
        let stroke_operation = path
            .stroke()
            .map(|stroke| config.stroke_operation(stroke.paint()))
            .filter(|operation| *operation != StrokeOperation::Ignore);
        let engraved_fill = path
            .fill()
            .filter(|fill| config.fill_operation(fill.paint()) == FillOperation::Engrave);
        if stroke_operation.is_none() && engraved_fill.is_none() {
            return Ok(());
        }
        let data = path
            .data()
            .clone()
            .transform(path.abs_transform())
            .filter(|data| is_in_range(data.bounds()))
            .ok_or(Error::Coordinates)?;
        if let Some(operation) = stroke_operation {
            for subpath in Flatten::new(&data, MAX_POINTS - self.point_count) {
                let subpath = subpath?;
                self.count_points(subpath.points.len())?;
                match operation {
                    StrokeOperation::Cut => self.cuts.add(&subpath.points, subpath.closure),
                    StrokeOperation::Score => self.scores.push(subpath),
                    StrokeOperation::Ignore => unreachable!("ignored strokes are skipped above"),
                }
            }
        }
        let Some(fill) = engraved_fill else {
            return Ok(());
        };
        self.count_points(data.points().len())?;
        let rule = match fill.rule() {
            usvg::FillRule::NonZero => FillRule::Winding,
            usvg::FillRule::EvenOdd => FillRule::EvenOdd,
        };
        self.engraves.push(Engrave { path: data, rule });
        Ok(())
    }

    /// Counts `points` more points, failing past the most a sheet may have.
    fn count_points(&mut self, points: usize) -> Result<(), Error> {
        self.point_count += points;
        if self.point_count > MAX_POINTS {
            return Err(too_many_points());
        }
        Ok(())
    }
}

fn too_many_points() -> Error {
    Error::TooManyPoints {
        max_points: MAX_POINTS,
    }
}

/// Whether the rectangle lies within `MAX_COORDINATE_PX` of the origin.
fn is_in_range(bounds: Rect) -> bool {
    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
        .iter()
        .all(|coordinate| coordinate.abs() <= MAX_COORDINATE_PX)
}

fn point_bounds<'a>(points: impl Iterator<Item = &'a Point>) -> Option<Rect> {
    points
        .filter_map(|point| Rect::from_ltrb(point.x, point.y, point.x, point.y))
        .reduce(union)
}

/// The smallest rectangle holding both.
pub fn union(a: Rect, b: Rect) -> Rect {
    Rect::from_ltrb(
        a.left().min(b.left()),
        a.top().min(b.top()),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
    .expect("the union of two valid rectangles is valid")
}

/// The subpaths of a path, with curves replaced by chords, failing past a number of points.
struct Flatten<'a> {
    segments: PathSegmentsIter<'a>,
    points: Polyline,
    /// Points left before failing.
    remaining: usize,
    has_failed: bool,
}

impl<'a> Flatten<'a> {
    fn new(path: &'a Path, max_points: usize) -> Self {
        Self {
            segments: path.segments(),
            points: Vec::new(),
            remaining: max_points,
            has_failed: false,
        }
    }
}

impl Iterator for Flatten<'_> {
    type Item = Result<Subpath, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.has_failed {
            return None;
        }
        loop {
            if self.points.len() > self.remaining {
                self.has_failed = true;
                return Some(Err(too_many_points()));
            }
            let Some(segment) = self.segments.next() else {
                let points = std::mem::take(&mut self.points);
                return self.finish(points, Closure::Open);
            };
            let last = self.points.last().copied();
            let done = match (segment, last) {
                (PathSegment::MoveTo(p), _) => {
                    let points = std::mem::replace(&mut self.points, vec![p]);
                    self.finish(points, Closure::Open)
                }
                (PathSegment::Close, _) => {
                    let points = std::mem::take(&mut self.points);
                    self.finish(points, Closure::Closed)
                }
                (PathSegment::LineTo(p), _) => {
                    self.points.push(p);
                    None
                }
                (PathSegment::QuadTo(c, p), Some(start)) => {
                    let chords = chord_count(&[start, c, p]);
                    self.points
                        .extend((1..=chords).map(|i| quad(start, c, p, i as f32 / chords as f32)));
                    None
                }
                (PathSegment::CubicTo(c1, c2, p), Some(start)) => {
                    let chords = chord_count(&[start, c1, c2, p]);
                    self.points.extend(
                        (1..=chords).map(|i| cubic(start, c1, c2, p, i as f32 / chords as f32)),
                    );
                    None
                }
                (PathSegment::QuadTo(..) | PathSegment::CubicTo(..), None) => None,
            };
            if done.is_some() {
                return done;
            }
        }
    }
}

impl Flatten<'_> {
    /// The subpath through `points`, counted against the points left.
    fn finish(&mut self, points: Polyline, closure: Closure) -> Option<Result<Subpath, Error>> {
        let subpath = subpath(points, closure)?;
        self.remaining = self.remaining.saturating_sub(subpath.points.len());
        Some(Ok(subpath))
    }
}

/// The subpath through `points`, closed if `closure` says so or the ends of three or more points
/// meet; `None` for a single point, even if repeated.
fn subpath(mut points: Polyline, closure: Closure) -> Option<Subpath> {
    let first = *points.first()?;
    // Two points are a segment, however short.
    let ends_meet =
        points.len() > 2 && first.distance(points[points.len() - 1]) < cuts::JOIN_TOLERANCE_PX;
    if ends_meet {
        points.pop();
    }
    if points.len() < 2 {
        return None;
    }
    let closure = if ends_meet { Closure::Closed } else { closure };
    Some(Subpath { points, closure })
}

/// Number of chords for a curve, from the length of its control polygon.
fn chord_count(controls: &[Point]) -> usize {
    let length: f32 = controls
        .windows(2)
        .map(|pair| pair[0].distance(pair[1]))
        .sum();
    ((length / FLATTEN_STEP_PX).ceil() as usize).clamp(1, MAX_CHORDS_PER_CURVE)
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

/// Builds one path out of polylines, closing each if `closure` is closed.
pub fn polyline_path(polylines: &[Polyline], closure: Closure) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for points in polylines {
        append(&mut builder, points, closure);
    }
    builder.finish()
}

/// Builds one path out of subpaths, closing those that are closed.
pub fn subpath_path(subpaths: &[Subpath]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for subpath in subpaths {
        append(&mut builder, &subpath.points, subpath.closure);
    }
    builder.finish()
}

/// Adds the points to the builder as a new subpath of straight segments.
fn append(builder: &mut PathBuilder, points: &[Point], closure: Closure) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    builder.move_to(first.x, first.y);
    for point in rest {
        builder.line_to(point.x, point.y);
    }
    if closure == Closure::Closed {
        builder.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(svg: &str) -> Sheet {
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        Sheet::from_tree(&tree, &Config::default()).unwrap()
    }

    /// An SVG 100 mm by 60 mm, one user unit per millimetre, around `body`.
    fn svg(body: &str) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="60mm" viewBox="0 0 100 60">{body}</svg>"##
        )
    }

    #[test]
    fn colours_follow_the_standard() {
        let sheet = sheet(&svg(r##"
            <rect x="0" y="0" width="100" height="50" fill="none" stroke="#b0b0b0" stroke-width="0.1"/>
            <rect x="10" y="10" width="80" height="30" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <circle cx="20" cy="25" r="3" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M30 20 H70" fill="none" stroke="#0000ff" stroke-width="0.1"/>
            <path d="M75 15 V35" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <rect x="40" y="25" width="10" height="5" fill="#000000"/>
        "##));
        assert_eq!(sheet.material.len(), 2);
        assert_eq!(sheet.slits.len(), 1);
        assert_eq!(sheet.scores.len(), 1);
        assert_eq!(sheet.engraves.len(), 1);
    }

    #[test]
    fn text_is_ignored() {
        let sheet = sheet(&svg(r##"
            <rect x="10" y="10" width="80" height="30" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <text x="20" y="25" font-size="5" fill="none" stroke="#0000ff" stroke-width="0.1">LABEL</text>
            <text x="20" y="35" font-size="5" fill="#000000">ENGRAVED</text>
        "##));
        assert_eq!(sheet.material.len(), 1);
        assert!(sheet.scores.is_empty());
        assert!(sheet.engraves.is_empty());
    }

    #[test]
    fn closed_scores_keep_their_closing_segment() {
        let sheet = sheet(&svg(
            r##"<path d="M20 10 H80 V40 H20 Z" fill="none" stroke="#0000ff" stroke-width="0.1"/>"##,
        ));
        let [frame] = sheet.scores.as_slice() else {
            panic!("expected one score")
        };
        assert_eq!(frame.closure, Closure::Closed);
        let path = subpath_path(&sheet.scores).unwrap();
        let closes = path
            .segments()
            .filter(|segment| *segment == PathSegment::Close)
            .count();
        assert_eq!(closes, 1);
    }

    #[test]
    fn duplicate_outlines_make_one_part() {
        let sheet = sheet(&svg(r##"
            <rect x="10" y="10" width="80" height="40" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <rect x="10" y="10" width="80" height="40" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M90 50 V10 H10 V50 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        "##));
        assert_eq!(sheet.material.len(), 1);
    }

    #[test]
    fn separate_segments_are_joined() {
        let sheet = sheet(&svg(r##"
            <line x1="10" y1="10" x2="90" y2="10" stroke="#00a000" stroke-width="0.1"/>
            <line x1="10" y1="50" x2="90" y2="50" stroke="#00a000" stroke-width="0.1"/>
            <line x1="90" y1="10" x2="90" y2="50" stroke="#00a000" stroke-width="0.1"/>
            <path d="M10 50 V30 M10 30.05 V10" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <path d="M40 30 H60" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        "##));
        let [outline] = sheet.material.as_slice() else {
            panic!("expected one part, got {}", sheet.material.len())
        };
        let bounds = Rect::from_points(outline).unwrap();
        assert!(
            (bounds.width() - 80.0 * PX_PER_MM).abs() < 0.5,
            "{bounds:?}"
        );
        assert_eq!(sheet.slits.len(), 1, "the line inside stays a slit");
    }

    #[test]
    fn outlines_with_short_segments_close() {
        // A corner rounded by lines shorter than the join tolerance, as DXF conversions write.
        let corner: String = (0..8)
            .map(|i| {
                let angle = |i: usize| std::f32::consts::FRAC_PI_2 * i as f32 / 8.0;
                let (a, b) = (angle(i), angle(i + 1));
                format!(
                    r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#00a000" stroke-width="0.1"/>"##,
                    89.5 + 0.5 * a.sin(),
                    10.5 - 0.5 * a.cos(),
                    89.5 + 0.5 * b.sin(),
                    10.5 - 0.5 * b.cos(),
                )
            })
            .collect();
        let sheet = sheet(&svg(&format!(
            r##"{corner}<path d="M90 10.5 V50 H10 V10 H89.5" fill="none" stroke="#00a000" stroke-width="0.1"/>"##
        )));
        assert_eq!(sheet.material.len(), 1);
        assert!(sheet.slits.is_empty());
    }

    #[test]
    fn degenerate_closed_cuts_are_not_parts() {
        let sheet = sheet(&svg(r##"
            <path d="M10 10 L10 10 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M20 10 L90 10 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        "##));
        assert!(sheet.material.is_empty());
        assert_eq!(sheet.slits.len(), 1);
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
        let [circle] = sheet.material.as_slice() else {
            panic!("expected one contour")
        };
        assert!(circle.len() > 16);
        let centre = Point::from_xy(50.0 * PX_PER_MM, 50.0 * PX_PER_MM);
        let radius = 40.0 * PX_PER_MM;
        for point in circle {
            assert!((point.distance(centre) - radius).abs() < 0.5, "{point:?}");
        }
    }

    #[test]
    fn far_coordinates_are_an_error() {
        let tree = usvg::Tree::from_str(
            &svg(r##"<path d="M0 0 H1e30" fill="none" stroke="#ff0000" stroke-width="0.1"/>"##),
            &usvg::Options::default(),
        )
        .unwrap();
        assert!(matches!(
            Sheet::from_tree(&tree, &Config::default()),
            Err(Error::Coordinates)
        ));
    }

    #[test]
    fn huge_drawings_are_an_error() {
        let circles: String = (0..2000)
            .map(|i| {
                format!(
                    r##"<circle cx="{}" cy="30" r="20" fill="none" stroke="#ff0000" stroke-width="0.1"/>"##,
                    i % 50
                )
            })
            .collect();
        let tree = usvg::Tree::from_str(&svg(&circles), &usvg::Options::default()).unwrap();
        assert!(matches!(
            Sheet::from_tree(&tree, &Config::default()),
            Err(Error::TooManyPoints { .. })
        ));
    }
}
