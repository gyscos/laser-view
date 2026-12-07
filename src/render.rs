//! Draws a sheet as a tilted 3D view of the cut parts.
//!
//! The view is orthographic, so the bottom and top planes of the sheet are the same affine image of
//! the SVG, offset vertically by the projected thickness: parts are drawn as their cut walls, back
//! to front, then their top face with the engraves and scores on it.

use tiny_skia::{
    Color, FillRule, Mask, Paint, Path, PathBuilder, PathSegment, Pixmap, Point, Rect, Stroke,
    Transform,
};

use crate::colour::Colour;
use crate::cuts::Segment;
use crate::palette::Palette;
use crate::sheet::{Closure, PX_PER_MM, Sheet, polyline_path, subpath_path};

/// Rotation of the sheet about the vertical axis, in degrees.
const YAW_DEG: f32 = -12.0;
/// Angle between the line of sight and the sheet, in degrees.
const ELEVATION_DEG: f32 = 55.0;
/// Empty border around the parts, as a fraction of the thumbnail size.
const MARGIN_FRACTION: f32 = 0.04;
/// Smallest drawn wall height, in thumbnail pixels, so that thin sheets still read as 3D.
const MIN_WALL_PX: f32 = 3.0;
/// Fixed-point steps that solve for the scale giving walls their smallest height: the rise is
/// small next to the sheet, so it converges in a few.
const MIN_WALL_STEPS: usize = 4;
/// Drop shadow offset, as a fraction of the wall height.
const SHADOW_OFFSET_FRACTION: f32 = 0.6;
/// Margin of the plain board drawn under marks that no part holds, in millimetres.
const BOARD_MARGIN_MM: f32 = 5.0;
/// Larger side of the mask that tells whether marks lie on the parts, in mask pixels.
const PARTS_MASK_PX: f32 = 1024.0;
/// Finest resolution of that mask, in mask pixels per millimetre.
const MAX_PARTS_MASK_PX_PER_MM: f32 = 4.0;
/// Distance from the parts under which a mark still counts as on them, in millimetres.
const ON_PART_TOLERANCE_MM: f32 = 0.5;
/// Width of a score or slit on the material, in millimetres.
const BEAM_WIDTH_MM: f32 = 0.2;
/// Narrowest drawn line, in thumbnail pixels.
const MIN_LINE_PX: f32 = 1.0;
/// Width of the charred rim drawn along the top edge of cuts, in thumbnail pixels.
const RIM_PX: f32 = 0.75;
/// Width of the outline drawn around each wall in its own colour, which hides the anti-aliasing
/// seams between neighbouring walls, in thumbnail pixels.
const SEAM_PX: f32 = 0.5;
/// Times the material is filled or stroked: shadow, top face, mask and rim.
const MATERIAL_PASSES: f32 = 4.0;
/// Cost of a wall pixel next to a pixel of a large fill: walls are many small paths.
const WALL_COST: f32 = 12.0;
/// Cost of building and filling one wall besides its pixels, in wall pixels.
const WALL_OVERHEAD_PX: f32 = 300.0;
/// Cost of a line pixel next to a pixel of a large fill: each line is stroked into a path first.
const LINE_COST: f32 = 17.0;
/// Most drawing work, in pixels of a large fill, overlaps counted each time: about two seconds.
const MAX_DRAW_COST_PX: f32 = 1e9;

/// Shade of the rim drawn along the top of the cut edges, relative to the edge colour.
const RIM_SHADE: f32 = 0.86;
/// Opacity of the rim.
const RIM_ALPHA: u8 = 0x90;
const SHADOW: Colour = Colour::rgb(0, 0, 0);
const SHADOW_ALPHA: u8 = 0x30;
/// Direction of the light on the walls, in the rotated plane (y towards the viewer).
const LIGHT: Point = Point { x: -0.45, y: 0.89 };
/// Brightness of a wall facing away from the light.
const AMBIENT: f32 = 0.55;

#[derive(Debug)]
pub enum Error {
    /// The SVG has nothing to cut, score or engrave.
    Empty,
    /// The sheet cannot be projected into an image: too large or degenerate.
    Projection,
    /// An image or mask cannot be allocated: zero or too large.
    Size { width_px: u32, height_px: u32 },
    /// Drawing would take too long.
    TooComplex,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "nothing to cut, score or engrave"),
            Self::Projection => write!(f, "the sheet cannot be drawn: too large or degenerate"),
            Self::Size {
                width_px,
                height_px,
            } => write!(f, "cannot make a {width_px}x{height_px} px image"),
            Self::TooComplex => write!(f, "the drawing is too complex to draw"),
        }
    }
}

impl std::error::Error for Error {}

/// What the top face of the drawing is.
enum Layout<'a> {
    /// The parts, which hold every mark.
    Parts {
        /// The non-zero winding interior of the parts.
        material: Path,
        walls: &'a [Segment],
    },
    /// A plain board around all the marks, as some lie outside every part (calibration and
    /// test files): the cuts are drawn as lines on it.
    Board { material: Path, walls: Vec<Segment> },
}

impl Layout<'_> {
    fn material(&self) -> &Path {
        match self {
            Self::Parts { material, .. } | Self::Board { material, .. } => material,
        }
    }

    fn walls(&self) -> &[Segment] {
        match self {
            Self::Parts { walls, .. } => walls,
            Self::Board { walls, .. } => walls,
        }
    }
}

/// Placement of the sheet in the thumbnail.
struct Camera {
    /// From SVG pixels on the bottom plane to thumbnail pixels.
    bottom: Transform,
    /// From SVG pixels on the top plane to thumbnail pixels.
    top: Transform,
    /// From SVG pixels to the drop shadow on the ground, in thumbnail pixels.
    shadow: Transform,
    /// Thumbnail pixels per SVG pixel along the sheet.
    scale: f32,
    width_px: u32,
    height_px: u32,
}

impl Camera {
    /// Fits the sheet bounded by `plan` into a thumbnail whose larger side is `size_px`.
    fn fit(plan: &Path, thickness_mm: f32, size_px: u32) -> Option<Self> {
        let tilt =
            Transform::from_rotate(YAW_DEG).post_scale(1.0, ELEVATION_DEG.to_radians().sin());
        let projected = plan.clone().transform(tilt)?.bounds();
        let rise_per_mm = PX_PER_MM * ELEVATION_DEG.to_radians().cos();
        let usable_px = size_px as f32 * (1.0 - 2.0 * MARGIN_FRACTION);

        let scale_for = |rise: f32| {
            let height = projected.height() + rise * (1.0 + SHADOW_OFFSET_FRACTION);
            let width = projected.width() + rise * SHADOW_OFFSET_FRACTION;
            usable_px / width.max(height)
        };
        let mut rise = thickness_mm * rise_per_mm;
        let mut scale = scale_for(rise);
        if rise * scale < MIN_WALL_PX {
            // Solves rise * scale_for(rise) = MIN_WALL_PX.
            for _ in 0..MIN_WALL_STEPS {
                rise = MIN_WALL_PX / scale;
                scale = scale_for(rise);
            }
        }
        if !(scale.is_finite() && scale > 0.0) {
            return None;
        }

        let shadow = rise * SHADOW_OFFSET_FRACTION;
        let content_width = (projected.width() + shadow) * scale;
        let content_height = (projected.height() + rise + shadow) * scale;
        let margin_px = size_px as f32 * MARGIN_FRACTION;
        let width_px = ((content_width + 2.0 * margin_px).ceil() as u32).min(size_px);
        let height_px = ((content_height + 2.0 * margin_px).ceil() as u32).min(size_px);
        let bottom = tilt
            .post_translate(-projected.left(), -projected.top() + rise)
            .post_scale(scale, scale)
            .post_translate(margin_px, margin_px);
        let top = bottom.post_translate(0.0, -rise * scale);
        let shadow = bottom.post_translate(shadow * scale, shadow * scale);
        Some(Self {
            bottom,
            top,
            shadow,
            scale,
            width_px,
            height_px,
        })
    }

    /// Thumbnail line width for a laser line, at least one pixel.
    fn line_px(&self) -> f32 {
        (BEAM_WIDTH_MM * PX_PER_MM * self.scale).max(MIN_LINE_PX)
    }
}

/// Draws the sheet cut from material `thickness_mm` thick, in the colours of `palette`, with its
/// larger side `size_px` long.
pub fn draw(
    sheet: &Sheet,
    thickness_mm: f32,
    palette: Palette,
    size_px: u32,
) -> Result<Pixmap, Error> {
    let layout = layout(sheet)?;
    let material = layout.material();
    let camera = Camera::fit(material, thickness_mm, size_px).ok_or(Error::Projection)?;
    let walls = walls(&camera, layout.walls());
    let lines = lines(sheet, &layout, palette);
    let cost = draw_cost(&camera, material, &walls, sheet, &lines);
    if cost > MAX_DRAW_COST_PX {
        return Err(Error::TooComplex);
    }
    let mut pixmap = Pixmap::new(camera.width_px, camera.height_px).ok_or(Error::Size {
        width_px: camera.width_px,
        height_px: camera.height_px,
    })?;

    pixmap.fill_path(
        material,
        &paint(SHADOW, SHADOW_ALPHA),
        FillRule::Winding,
        camera.shadow,
        None,
    );
    draw_walls(&mut pixmap, walls, palette.edge);
    pixmap.fill_path(
        material,
        &opaque(palette.material),
        FillRule::Winding,
        camera.top,
        None,
    );
    draw_on_top(&mut pixmap, &camera, sheet, material, palette, lines)?;
    Ok(pixmap)
}

/// The parts, or a board when some marks lie outside every part.
fn layout(sheet: &Sheet) -> Result<Layout<'_>, Error> {
    let bounds = sheet.bounds().ok_or(Error::Empty)?;
    if let Some(material) = polyline_path(&sheet.material, Closure::Closed)
        && !has_loose_marks(sheet, &material, bounds)?
    {
        return Ok(Layout::Parts {
            material,
            walls: &sheet.walls,
        });
    }
    let margin = BOARD_MARGIN_MM * PX_PER_MM;
    let board = Rect::from_ltrb(
        bounds.left() - margin,
        bounds.top() - margin,
        bounds.right() + margin,
        bounds.bottom() + margin,
    )
    .ok_or(Error::Projection)?;
    let corners = [
        Point::from_xy(board.left(), board.top()),
        Point::from_xy(board.right(), board.top()),
        Point::from_xy(board.right(), board.bottom()),
        Point::from_xy(board.left(), board.bottom()),
    ];
    let walls = (0..corners.len())
        .map(|i| [corners[i], corners[(i + 1) % corners.len()]])
        .collect();
    let material = polyline_path(&[corners.to_vec()], Closure::Closed).ok_or(Error::Projection)?;
    Ok(Layout::Board { material, walls })
}

/// Whether any slit, score or engrave lies entirely outside the `material` of the parts.
fn has_loose_marks(sheet: &Sheet, material: &Path, bounds: Rect) -> Result<bool, Error> {
    let scale = (PARTS_MASK_PX / bounds.width().max(bounds.height()))
        .min(MAX_PARTS_MASK_PX_PER_MM / PX_PER_MM);
    let width_px = (bounds.width() * scale).ceil() as u32 + 1;
    let height_px = (bounds.height() * scale).ceil() as u32 + 1;
    let mut mask = Mask::new(width_px, height_px).ok_or(Error::Size {
        width_px,
        height_px,
    })?;
    let to_mask = Transform::from_translate(-bounds.left(), -bounds.top()).post_scale(scale, scale);
    mask.fill_path(material, FillRule::Winding, false, to_mask);
    let reach_px = (ON_PART_TOLERANCE_MM * PX_PER_MM * scale).ceil() as i64;

    let on_part = |point: Point| {
        let x = ((point.x - bounds.left()) * scale) as i64;
        let y = ((point.y - bounds.top()) * scale) as i64;
        (y - reach_px..=y + reach_px).any(|y| {
            (x - reach_px..=x + reach_px).any(|x| {
                let inside =
                    (0..i64::from(width_px)).contains(&x) && (0..i64::from(height_px)).contains(&y);
                inside && mask.data()[(y * i64::from(width_px) + x) as usize] > 0
            })
        })
    };
    // A mark that runs past the edge of a part, such as an engrave bleeding over it, is on it.
    let is_loose_slit = sheet
        .slits
        .iter()
        .any(|slit| !with_midpoints(slit).any(on_part));
    let is_loose_score = sheet
        .scores
        .iter()
        .any(|score| !with_midpoints(&score.points).any(on_part));
    let is_loose_engrave = sheet.engraves.iter().any(|engrave| {
        let bounds = engrave.path.bounds();
        let centre = Point::from_xy(
            (bounds.left() + bounds.right()) / 2.0,
            (bounds.top() + bounds.bottom()) / 2.0,
        );
        !end_points(&engrave.path).chain([centre]).any(on_part)
    });
    Ok(is_loose_slit || is_loose_score || is_loose_engrave)
}

/// The points of a line and the middles of its segments.
fn with_midpoints(points: &[Point]) -> impl Iterator<Item = Point> + '_ {
    let middles = points
        .windows(2)
        .map(|pair| Point::from_xy((pair[0].x + pair[1].x) / 2.0, (pair[0].y + pair[1].y) / 2.0));
    points.iter().copied().chain(middles)
}

/// The points where the segments of `path` end, without the control points of curves.
fn end_points(path: &Path) -> impl Iterator<Item = Point> + '_ {
    path.segments().filter_map(|segment| match segment {
        PathSegment::MoveTo(p)
        | PathSegment::LineTo(p)
        | PathSegment::QuadTo(_, p)
        | PathSegment::CubicTo(_, _, p) => Some(p),
        PathSegment::Close => None,
    })
}

struct Wall {
    /// Corners in thumbnail pixels: the two on the bottom plane, then the two above them.
    corners: [Point; 4],
    /// Screen depth: larger is nearer to the viewer.
    depth: f32,
    brightness: f32,
}

/// The wall under every wall segment, far ones first.
fn walls(camera: &Camera, segments: &[Segment]) -> Vec<Wall> {
    let yaw = Transform::from_rotate(YAW_DEG);
    let mut walls: Vec<Wall> = segments
        .iter()
        .filter_map(|&[a, b]| wall(camera, &yaw, a, b))
        .collect();
    walls.sort_by(|a, b| a.depth.total_cmp(&b.depth));
    walls
}

fn wall(camera: &Camera, yaw: &Transform, a: Point, b: Point) -> Option<Wall> {
    let mut plan = [a, b];
    yaw.map_points(&mut plan);
    let mut direction = plan[1] - plan[0];
    if !direction.normalize() {
        return None;
    }
    let normal = Point::from_xy(-direction.y, direction.x);
    let facing = if normal.y >= 0.0 { normal } else { -normal };
    let lit = (facing.x * LIGHT.x + facing.y * LIGHT.y).max(0.0);
    let brightness = AMBIENT + (1.0 - AMBIENT) * lit;

    let mut corners = [a, b, b, a];
    camera.bottom.map_points(&mut corners[..2]);
    camera.top.map_points(&mut corners[2..]);
    let depth = corners[0].y.max(corners[1].y);
    Some(Wall {
        corners,
        depth,
        brightness,
    })
}

/// A set of lines drawn on the top face.
struct Lines {
    path: Option<Path>,
    colour: Colour,
}

/// The scores and slits, and on a board the cuts.
fn lines(sheet: &Sheet, layout: &Layout, palette: Palette) -> Vec<Lines> {
    let mut lines = vec![
        Lines {
            path: subpath_path(&sheet.scores),
            colour: palette.score,
        },
        Lines {
            path: segment_path(&sheet.slits),
            colour: palette.slit,
        },
    ];
    if let Layout::Board { .. } = layout {
        lines.push(Lines {
            path: segment_path(&sheet.cut_edges),
            colour: palette.slit,
        });
    }
    lines
}

fn segment_path(segments: &[Segment]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for [a, b] in segments {
        builder.move_to(a.x, a.y);
        builder.line_to(b.x, b.y);
    }
    builder.finish()
}

/// Rough drawing work, in pixels of a large fill, overlaps counted each time: filling a path costs
/// the rows its edges cross and the pixels it covers.
fn draw_cost(
    camera: &Camera,
    material: &Path,
    walls: &[Wall],
    sheet: &Sheet,
    lines: &[Lines],
) -> f32 {
    let fill_cost = |path: &Path| {
        let rows: f32 = path
            .points()
            .windows(2)
            .map(|pair| (pair[1].y - pair[0].y).abs())
            .sum();
        let bounds = path.bounds();
        rows * camera.scale + bounds.width() * bounds.height() * camera.scale * camera.scale
    };
    let wall_cost: f32 = walls
        .iter()
        .filter_map(|wall| {
            let bounds = Rect::from_points(&wall.corners)?;
            Some(WALL_OVERHEAD_PX + bounds.height() + quad_area(&wall.corners))
        })
        .sum();
    let engrave_cost: f32 = sheet.engraves.iter().map(|e| fill_cost(&e.path)).sum();
    let line_cost: f32 = lines
        .iter()
        .filter_map(|lines| lines.path.as_ref())
        .map(|path| {
            let length: f32 = path
                .points()
                .windows(2)
                .map(|pair| pair[0].distance(pair[1]))
                .sum();
            (length * camera.scale + path.len() as f32) * camera.line_px()
        })
        .sum();
    fill_cost(material) * MATERIAL_PASSES
        + wall_cost * WALL_COST
        + engrave_cost
        + line_cost * LINE_COST
}

/// Area of a quadrilateral, in square thumbnail pixels.
fn quad_area(corners: &[Point; 4]) -> f32 {
    let [a, b, c, d] = *corners;
    let diagonals = (c - a, d - b);
    (diagonals.0.x * diagonals.1.y - diagonals.0.y * diagonals.1.x).abs() / 2.0
}

/// Draws the walls in order, in shades of `edge`. Walls facing away from the viewer are hidden by
/// the top face, which is drawn afterwards.
fn draw_walls(pixmap: &mut Pixmap, walls: Vec<Wall>, edge: Colour) {
    let seam = Stroke {
        width: SEAM_PX,
        ..Stroke::default()
    };
    for wall in walls {
        let Some(path) = polyline_path(&[wall.corners.to_vec()], Closure::Closed) else {
            continue;
        };
        let paint = opaque(edge.darkened(wall.brightness));
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        pixmap.stroke_path(&path, &paint, &seam, Transform::identity(), None);
    }
}

/// Draws the rims of the cut edges, engraves and lines on the top face, clipped to the material.
fn draw_on_top(
    pixmap: &mut Pixmap,
    camera: &Camera,
    sheet: &Sheet,
    material: &Path,
    palette: Palette,
    lines: Vec<Lines>,
) -> Result<(), Error> {
    let mut mask = Mask::new(pixmap.width(), pixmap.height()).ok_or(Error::Size {
        width_px: pixmap.width(),
        height_px: pixmap.height(),
    })?;
    mask.fill_path(material, FillRule::Winding, true, camera.top);

    let rim = Stroke {
        width: RIM_PX,
        ..Stroke::default()
    };
    let edges = material
        .clone()
        .transform(camera.top)
        .ok_or(Error::Projection)?;
    pixmap.stroke_path(
        &edges,
        &paint(palette.edge.darkened(RIM_SHADE), RIM_ALPHA),
        &rim,
        Transform::identity(),
        Some(&mask),
    );
    for engrave in &sheet.engraves {
        pixmap.fill_path(
            &engrave.path,
            &opaque(palette.engrave),
            engrave.rule,
            camera.top,
            Some(&mask),
        );
    }
    let line = Stroke {
        width: camera.line_px(),
        ..Stroke::default()
    };
    for Lines { path, colour } in lines {
        let Some(path) = path else {
            continue;
        };
        let path = path.transform(camera.top).ok_or(Error::Projection)?;
        pixmap.stroke_path(
            &path,
            &opaque(colour),
            &line,
            Transform::identity(),
            Some(&mask),
        );
    }
    Ok(())
}

fn opaque(colour: Colour) -> Paint<'static> {
    paint(colour, u8::MAX)
}

fn paint(colour: Colour, alpha: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(
        colour.red,
        colour.green,
        colour.blue,
        alpha,
    ));
    paint.anti_alias = true;
    paint
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_svg(svg: &str, size_px: u32) -> Pixmap {
        render_svg_in(svg, Palette::WOOD, size_px)
    }

    fn render_svg_in(svg: &str, palette: Palette, size_px: u32) -> Pixmap {
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        draw(
            &Sheet::from_tree(&tree, &crate::config::Config::default()).unwrap(),
            3.0,
            palette,
            size_px,
        )
        .unwrap()
    }

    fn alpha_at(pixmap: &Pixmap, x: u32, y: u32) -> u8 {
        pixmap.pixel(x, y).unwrap().alpha()
    }

    #[test]
    fn larger_side_matches_the_size() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200mm" height="50mm" viewBox="0 0 200 50">
            <rect x="0" y="0" width="200" height="50" fill="none" stroke="#00a000" stroke-width="0.1"/>
        </svg>"##;
        let pixmap = render_svg(svg, 256);
        assert_eq!(
            pixmap.width().max(pixmap.height()),
            256,
            "{}x{}",
            pixmap.width(),
            pixmap.height()
        );
        assert!(pixmap.height() < pixmap.width());
    }

    #[test]
    fn holes_show_the_background() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
            <rect x="0" y="0" width="100" height="100" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <rect x="30" y="30" width="40" height="40" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        </svg>"##;
        let pixmap = render_svg(svg, 256);
        let (cx, cy) = (pixmap.width() / 2, pixmap.height() / 2);
        assert_eq!(
            alpha_at(&pixmap, cx, cy),
            0,
            "the middle of the hole is empty"
        );
        assert_eq!(
            alpha_at(&pixmap, cx, pixmap.height() / 8),
            255,
            "the frame is solid"
        );
    }

    #[test]
    fn engraves_only_are_drawn_on_a_board() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50mm" height="50mm" viewBox="0 0 50 50">
            <circle cx="25" cy="25" r="10" fill="#000000"/>
        </svg>"##;
        let pixmap = render_svg(svg, 128);
        let centre = pixmap
            .pixel(pixmap.width() / 2, pixmap.height() / 2)
            .unwrap();
        assert_eq!(centre.alpha(), 255);
        assert_eq!(centre.red(), Palette::WOOD.engrave.red);
    }

    #[test]
    fn the_palette_colours_the_sheet() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50mm" height="50mm" viewBox="0 0 50 50">
            <rect x="0" y="0" width="50" height="50" fill="none" stroke="#00a000" stroke-width="0.1"/>
        </svg>"##;
        let material = Colour::rgb(0x22, 0x22, 0x26);
        let palette = Palette {
            material,
            ..Palette::WOOD
        };
        let pixmap = render_svg_in(svg, palette, 128);
        let centre = pixmap
            .pixel(pixmap.width() / 2, pixmap.height() / 2)
            .unwrap();
        assert_eq!(
            [centre.red(), centre.green(), centre.blue(), centre.alpha()],
            [material.red, material.green, material.blue, u8::MAX]
        );
    }

    #[test]
    fn marks_outside_the_parts_are_drawn_on_a_board() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
            <path d="M10 10 H90 M10 90 H90" fill="none" stroke="#0000ff" stroke-width="0.1"/>
            <rect x="40" y="40" width="20" height="20" fill="none" stroke="#ff0000" stroke-width="0.1"/>
        </svg>"##;
        let pixmap = render_svg(svg, 256);
        assert_eq!(
            alpha_at(&pixmap, pixmap.width() / 2, pixmap.height() / 4),
            255,
            "the board around the scores is solid"
        );
    }

    #[test]
    fn marks_on_the_parts_keep_the_parts() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
            <rect x="0" y="0" width="100" height="100" fill="none" stroke="#00a000" stroke-width="0.1"/>
            <rect x="30" y="30" width="40" height="40" fill="none" stroke="#ff0000" stroke-width="0.1"/>
            <path d="M10 10 H90" fill="none" stroke="#0000ff" stroke-width="0.1"/>
        </svg>"##;
        let pixmap = render_svg(svg, 256);
        assert_eq!(
            alpha_at(&pixmap, pixmap.width() / 2, pixmap.height() / 2),
            0,
            "the hole stays empty"
        );
    }

    #[test]
    fn empty_sheets_are_an_error() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50mm" height="50mm" viewBox="0 0 50 50">
            <rect x="0" y="0" width="50" height="50" fill="none" stroke="#b0b0b0" stroke-width="0.1"/>
        </svg>"##;
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        assert!(matches!(
            draw(
                &Sheet::from_tree(&tree, &crate::config::Config::default()).unwrap(),
                3.0,
                Palette::WOOD,
                128
            ),
            Err(Error::Empty)
        ));
    }
}
