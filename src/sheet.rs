//! Laser operations read from an SVG, classified by colour.

use std::collections::{HashMap, HashSet};

use tiny_skia::{FillRule, Path, PathBuilder, PathSegment, PathSegmentsIter, Point, Rect};
use usvg::Node;

use crate::config::{Config, FillOperation, StrokeOperation};

/// SVG user units per millimetre, as usvg resolves `mm` lengths (96 dpi).
pub const PX_PER_MM: f32 = 96.0 / 25.4;

/// Largest length of the chords that replace a curve, in SVG pixels.
const FLATTEN_STEP_PX: f32 = 2.0;
/// Most chords a single curve segment is split into.
const MAX_CHORDS_PER_CURVE: usize = 64;
/// Distance under which two cut ends count as joined, in millimetres: the beam cuts through a
/// narrower gap.
const JOIN_TOLERANCE_MM: f32 = 0.1;
/// Grid on which closed cuts are compared to find duplicates, in millimetres.
const DUPLICATE_GRID_MM: f32 = 0.01;
/// Smallest area enclosed by a part, in square millimetres; closed cuts around less are slits.
const MIN_PART_AREA_MM2: f32 = 0.01;
/// Most points in a sheet, counting cuts and scores after flattening and engrave outlines. It
/// bounds the time and memory a render takes: real sheets have a few tens of thousands.
const MAX_POINTS: usize = 500_000;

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
    /// Closed cuts, each listed once: the material is their even-odd interior.
    pub contours: Vec<Polyline>,
    /// Cuts that do not close, such as living hinge slits.
    pub slits: Vec<Polyline>,
    pub scores: Vec<Subpath>,
    pub engraves: Vec<Engrave>,
}

#[derive(Debug)]
pub enum Error {
    TooComplex { max_points: usize },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooComplex { max_points } => {
                write!(f, "the drawing has more than {max_points} points")
            }
        }
    }
}

impl std::error::Error for Error {}

/// Operations as read from the SVG, before cuts are joined.
#[derive(Default)]
struct Marks {
    closed_cuts: Vec<Polyline>,
    open_cuts: Vec<Polyline>,
    scores: Vec<Subpath>,
    engraves: Vec<Engrave>,
    point_count: usize,
}

impl Sheet {
    pub fn from_tree(tree: &usvg::Tree, config: &Config) -> Result<Self, Error> {
        let mut marks = Marks::default();
        marks.add_group(tree.root(), config)?;
        let mut sheet = Self {
            scores: marks.scores,
            engraves: marks.engraves,
            ..Self::default()
        };
        let closed = marks.closed_cuts.into_iter().map(|points| Subpath {
            points,
            closure: Closure::Closed,
        });
        let mut seen = HashSet::new();
        for cut in Chains::new(marks.open_cuts).chain(closed) {
            match cut.closure {
                Closure::Open => sheet.slits.push(cut.points),
                Closure::Closed if area_mm2(&cut.points) < MIN_PART_AREA_MM2 => {
                    sheet.slits.push(cut.points);
                }
                // The same outline cut twice still makes one part.
                Closure::Closed if !seen.insert(outline_key(&cut.points)) => {}
                Closure::Closed => sheet.contours.push(cut.points),
            }
        }
        Ok(sheet)
    }

    /// Bounds of every operation; `None` for a sheet with nothing to cut, score or engrave.
    pub fn bounds(&self) -> Option<Rect> {
        let lines = self
            .contours
            .iter()
            .chain(&self.slits)
            .chain(self.scores.iter().map(|score| &score.points))
            .flatten();
        let point_bounds = point_bounds(lines);
        self.engraves
            .iter()
            .map(|engrave| engrave.path.bounds())
            .chain(point_bounds)
            .reduce(|a, b| union(&a, &b))
    }

    /// Bounds of the closed cuts; `None` without any.
    pub fn contour_bounds(&self) -> Option<Rect> {
        point_bounds(self.contours.iter().flatten())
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
        let Some(data) = path.data().clone().transform(path.abs_transform()) else {
            return Ok(());
        };
        if let Some(stroke) = path.stroke() {
            let operation = config.stroke_operation(stroke.paint());
            for subpath in Flatten::new(&data) {
                self.count(subpath.points.len())?;
                match (operation, subpath.closure) {
                    (StrokeOperation::Cut, Closure::Closed) => {
                        self.closed_cuts.push(subpath.points)
                    }
                    (StrokeOperation::Cut, Closure::Open) => self.open_cuts.push(subpath.points),
                    (StrokeOperation::Score, _) => self.scores.push(subpath),
                    (StrokeOperation::Ignore, _) => {}
                }
            }
        }
        let Some(fill) = path.fill() else {
            return Ok(());
        };
        if config.fill_operation(fill.paint()) != FillOperation::Engrave {
            return Ok(());
        }
        self.count(data.points().len())?;
        let rule = match fill.rule() {
            usvg::FillRule::NonZero => FillRule::Winding,
            usvg::FillRule::EvenOdd => FillRule::EvenOdd,
        };
        self.engraves.push(Engrave { path: data, rule });
        Ok(())
    }

    fn count(&mut self, points: usize) -> Result<(), Error> {
        self.point_count += points;
        if self.point_count > MAX_POINTS {
            return Err(Error::TooComplex {
                max_points: MAX_POINTS,
            });
        }
        Ok(())
    }
}

fn point_bounds<'a>(points: impl Iterator<Item = &'a Point>) -> Option<Rect> {
    points
        .filter_map(|point| Rect::from_ltrb(point.x, point.y, point.x, point.y))
        .reduce(|a, b| union(&a, &b))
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

fn join_tolerance_px() -> f32 {
    JOIN_TOLERANCE_MM * PX_PER_MM
}

/// The subpaths of a path, with curves replaced by chords.
struct Flatten<'a> {
    segments: PathSegmentsIter<'a>,
    points: Polyline,
}

impl<'a> Flatten<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            segments: path.segments(),
            points: Vec::new(),
        }
    }
}

impl Iterator for Flatten<'_> {
    type Item = Subpath;

    fn next(&mut self) -> Option<Subpath> {
        loop {
            let Some(segment) = self.segments.next() else {
                return finish(std::mem::take(&mut self.points), Closure::Open);
            };
            let last = self.points.last().copied();
            let done = match (segment, last) {
                (PathSegment::MoveTo(p), _) => {
                    finish(std::mem::replace(&mut self.points, vec![p]), Closure::Open)
                }
                (PathSegment::Close, _) => {
                    finish(std::mem::take(&mut self.points), Closure::Closed)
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

/// A subpath out of `points`, closed if `closure` says so or its ends meet; `None` for a single
/// point, even if repeated.
fn finish(mut points: Polyline, closure: Closure) -> Option<Subpath> {
    if points.len() < 2 {
        return None;
    }
    let ends_meet = points[0].distance(points[points.len() - 1]) < join_tolerance_px();
    if ends_meet {
        points.pop();
    }
    if points.len() < 2 {
        return None;
    }
    let closure = if ends_meet { Closure::Closed } else { closure };
    Some(Subpath { points, closure })
}

/// Which end of a polyline.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Start,
    Finish,
}

/// An end of one of the polylines being chained.
#[derive(Clone, Copy)]
struct End {
    line: usize,
    side: Side,
}

/// Cell of a grid of points, as integer coordinates.
type Cell = [i64; 2];

/// Open cuts joined end to end, as drawn by exporters that write each segment of an outline
/// separately. A chain whose ends meet is closed.
struct Chains {
    lines: Vec<Option<Polyline>>,
    /// The ends of the lines, on a grid whose cells are the join tolerance wide.
    ends: HashMap<Cell, Vec<End>>,
    next: usize,
}

impl Chains {
    fn new(lines: Vec<Polyline>) -> Self {
        let mut ends: HashMap<Cell, Vec<End>> = HashMap::new();
        for (line, points) in lines.iter().enumerate() {
            let sides = [(points.first(), Side::Start), (points.last(), Side::Finish)];
            for (point, side) in sides {
                let Some(point) = point else { continue };
                ends.entry(end_cell(*point))
                    .or_default()
                    .push(End { line, side });
            }
        }
        Self {
            lines: lines.into_iter().map(Some).collect(),
            ends,
            next: 0,
        }
    }

    /// An end of a line not yet chained that lies within the join tolerance of `point`.
    fn end_near(&self, point: Point) -> Option<End> {
        let [x, y] = end_cell(point);
        let neighbours = (x - 1..=x + 1).flat_map(|x| (y - 1..=y + 1).map(move |y| [x, y]));
        neighbours
            .filter_map(|cell| self.ends.get(&cell))
            .flatten()
            .copied()
            .find(|end| {
                let Some(points) = &self.lines[end.line] else {
                    return false;
                };
                let end_point = match end.side {
                    Side::Start => points[0],
                    Side::Finish => points[points.len() - 1],
                };
                end_point.distance(point) < join_tolerance_px()
            })
    }

    /// Appends to `chain` the lines that continue it from its last point.
    fn extend(&mut self, chain: &mut Polyline) {
        while let Some(end) = chain.last().and_then(|last| self.end_near(*last)) {
            let Some(mut line) = self.lines[end.line].take() else {
                continue;
            };
            if end.side == Side::Finish {
                line.reverse();
            }
            chain.extend(line.into_iter().skip(1));
        }
    }
}

impl Iterator for Chains {
    type Item = Subpath;

    fn next(&mut self) -> Option<Subpath> {
        while self.next < self.lines.len() {
            let index = self.next;
            self.next += 1;
            let Some(mut chain) = self.lines[index].take() else {
                continue;
            };
            self.extend(&mut chain);
            if chain[0].distance(chain[chain.len() - 1]) >= join_tolerance_px() {
                chain.reverse();
                self.extend(&mut chain);
            }
            if let Some(subpath) = finish(chain, Closure::Open) {
                return Some(subpath);
            }
        }
        None
    }
}

fn end_cell(point: Point) -> Cell {
    grid_cell(point, join_tolerance_px(), f32::floor)
}

fn grid_cell(point: Point, size_px: f32, to_integer: fn(f32) -> f32) -> Cell {
    [
        to_integer(point.x / size_px) as i64,
        to_integer(point.y / size_px) as i64,
    ]
}

/// Area enclosed by a closed polyline, in square millimetres.
fn area_mm2(points: &[Point]) -> f32 {
    let next = points.iter().cycle().skip(1);
    let twice_area_px2: f32 = points
        .iter()
        .zip(next)
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum();
    (twice_area_px2 / 2.0).abs() / (PX_PER_MM * PX_PER_MM)
}

/// The points of a closed polyline on the duplicate grid, from the same corner and in the same
/// direction whatever the first point and direction of the cut.
fn outline_key(points: &[Point]) -> Vec<Cell> {
    let grid_px = DUPLICATE_GRID_MM * PX_PER_MM;
    let mut cells: Vec<Cell> = points
        .iter()
        .map(|point| grid_cell(*point, grid_px, f32::round))
        .collect();
    let forward = from_smallest(&cells);
    cells.reverse();
    let backward = from_smallest(&cells);
    forward.min(backward)
}

/// The cyclic sequence `cells`, rotated to start at its smallest cell.
fn from_smallest(cells: &[Cell]) -> Vec<Cell> {
    let start = cells
        .iter()
        .enumerate()
        .min_by_key(|(_, cell)| **cell)
        .map_or(0, |(index, _)| index);
    cells[start..]
        .iter()
        .chain(&cells[..start])
        .copied()
        .collect()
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
        if subpath.closure == Closure::Closed {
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
        assert_eq!(sheet.contours.len(), 2);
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
        assert_eq!(sheet.contours.len(), 1);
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
        assert_eq!(sheet.contours.len(), 1);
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
        let [outline] = sheet.contours.as_slice() else {
            panic!("expected one part, got {}", sheet.contours.len())
        };
        assert!((area_mm2(outline) - 80.0 * 40.0).abs() < 1.0);
        assert_eq!(sheet.slits.len(), 1, "the line inside stays a slit");
    }

    #[test]
    fn degenerate_closed_cuts_are_not_parts() {
        let sheet = sheet(&svg(r##"
            <path d="M10 10 L10 10 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M20 10 L90 10 Z" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        "##));
        assert!(sheet.contours.is_empty());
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
            Err(Error::TooComplex { .. })
        ));
    }
}
