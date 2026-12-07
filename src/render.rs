//! Draws a sheet as a tilted 3D view of the cut parts.
//!
//! The view is orthographic, so the bottom and top planes of the sheet are the same affine image of
//! the SVG, offset vertically by the projected thickness: parts are drawn as their cut walls, back
//! to front, then their top face with the engraves and scores on it.

use tiny_skia::{Color, FillRule, Mask, Paint, Path, Pixmap, Point, Rect, Stroke, Transform};

use crate::sheet::{Polyline, Sheet, polygon_path, polyline_path, subpath_path};

/// SVG user units per millimetre, as usvg resolves `mm` lengths (96 dpi).
pub const PX_PER_MM: f32 = 96.0 / 25.4;

/// Rotation of the sheet about the vertical axis, in degrees.
const YAW_DEG: f32 = -12.0;
/// Angle between the line of sight and the sheet, in degrees.
const ELEVATION_DEG: f32 = 55.0;
/// Empty border around the parts, as a fraction of the thumbnail size.
const MARGIN_FRACTION: f32 = 0.04;
/// Smallest drawn wall height, in thumbnail pixels, so that thin sheets still read as 3D.
const MIN_WALL_PX: f32 = 3.0;
/// Drop shadow offset, as a fraction of the wall height.
const SHADOW_OFFSET_FRACTION: f32 = 0.6;
/// Margin around sheets that have no closed cut, in millimetres.
const UNCUT_MARGIN_MM: f32 = 5.0;
/// Width of a score or slit on the material, in millimetres.
const BEAM_WIDTH_MM: f32 = 0.2;
/// Narrowest drawn line, in thumbnail pixels.
const MIN_LINE_PX: f32 = 1.0;
/// Width of the charred rim drawn along the top edge of cuts, in thumbnail pixels.
const RIM_PX: f32 = 0.75;

const WOOD: [u8; 3] = [0xdc, 0xb6, 0x8a];
const CHARRED_EDGE: [u8; 3] = [0x6a, 0x45, 0x2a];
const RIM: [u8; 4] = [0x5c, 0x3b, 0x24, 0x90];
const ENGRAVE: [u8; 3] = [0x7a, 0x52, 0x33];
const SCORE: [u8; 3] = [0x4a, 0x2f, 0x1c];
const SLIT: [u8; 3] = [0x2e, 0x1d, 0x12];
const SHADOW: [u8; 4] = [0x00, 0x00, 0x00, 0x30];
/// Direction of the light on the walls, in the rotated plane (y towards the viewer).
const LIGHT: Point = Point { x: -0.45, y: 0.89 };
/// Brightness of a wall facing away from the light.
const AMBIENT: f32 = 0.55;

#[derive(Debug)]
pub enum Error {
    /// The SVG has nothing to cut, score or engrave.
    Empty,
    /// The thumbnail size is zero or too large.
    Size { size_px: u32 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "nothing to cut, score or engrave"),
            Self::Size { size_px } => write!(f, "invalid thumbnail size: {size_px} px"),
        }
    }
}

impl std::error::Error for Error {}

/// Placement of the sheet in the thumbnail.
struct Camera {
    /// From SVG pixels on the bottom plane to thumbnail pixels.
    bottom: Transform,
    /// From SVG pixels on the top plane to thumbnail pixels.
    top: Transform,
    /// From SVG pixels to the drop shadow on the ground, in thumbnail pixels.
    shadow: Transform,
    /// Thumbnail pixels per millimetre along the sheet.
    px_per_mm: f32,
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
            // Solve rise * scale_for(rise) = MIN_WALL_PX by fixed point; it converges in a few steps
            // because the rise is small next to the sheet.
            for _ in 0..4 {
                rise = MIN_WALL_PX / scale;
                scale = scale_for(rise);
            }
        }

        let shadow = rise * SHADOW_OFFSET_FRACTION;
        let content_width = (projected.width() + shadow) * scale;
        let content_height = (projected.height() + rise + shadow) * scale;
        let margin_px = size_px as f32 * MARGIN_FRACTION;
        let width_px = (content_width + 2.0 * margin_px).ceil() as u32;
        let height_px = (content_height + 2.0 * margin_px).ceil() as u32;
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
            px_per_mm: PX_PER_MM * scale,
            width_px,
            height_px,
        })
    }

    /// Thumbnail line width for a laser line, at least one pixel.
    fn line_px(&self) -> f32 {
        (BEAM_WIDTH_MM * self.px_per_mm).max(MIN_LINE_PX)
    }
}

/// Renders the sheet cut from material `thickness_mm` thick, with its larger side `size_px` long.
pub fn render(sheet: &Sheet, thickness_mm: f32, size_px: u32) -> Result<Pixmap, Error> {
    let outline = outline(sheet).ok_or(Error::Empty)?;
    let material = polygon_path(&outline).ok_or(Error::Empty)?;
    let camera = Camera::fit(&material, thickness_mm, size_px).ok_or(Error::Empty)?;
    let mut pixmap =
        Pixmap::new(camera.width_px, camera.height_px).ok_or(Error::Size { size_px })?;

    pixmap.fill_path(
        &material,
        &paint(SHADOW),
        FillRule::EvenOdd,
        camera.shadow,
        None,
    );
    draw_walls(&mut pixmap, &camera, &outline);
    pixmap.fill_path(
        &material,
        &paint_rgb(WOOD),
        FillRule::EvenOdd,
        camera.top,
        None,
    );
    draw_on_top(&mut pixmap, &camera, sheet, &material, &outline);
    Ok(pixmap)
}

/// Closed contours of the parts, or a plain board around the marks when nothing is cut out.
fn outline(sheet: &Sheet) -> Option<Vec<Polyline>> {
    if !sheet.contours.is_empty() {
        return Some(sheet.contours.clone());
    }
    let bounds = sheet.bounds()?;
    let margin = UNCUT_MARGIN_MM * PX_PER_MM;
    let board = Rect::from_ltrb(
        bounds.left() - margin,
        bounds.top() - margin,
        bounds.right() + margin,
        bounds.bottom() + margin,
    )?;
    let corners = [
        Point::from_xy(board.left(), board.top()),
        Point::from_xy(board.right(), board.top()),
        Point::from_xy(board.right(), board.bottom()),
        Point::from_xy(board.left(), board.bottom()),
    ];
    Some(vec![corners.to_vec()])
}

struct Wall {
    path: Path,
    /// Screen depth: larger is nearer to the viewer.
    depth: f32,
    brightness: f32,
}

/// Draws the wall under every cut edge, far ones first. Walls facing away from the viewer are
/// hidden by the top face, which is drawn afterwards.
fn draw_walls(pixmap: &mut Pixmap, camera: &Camera, outline: &[Polyline]) {
    let yaw = Transform::from_rotate(YAW_DEG);
    let mut walls: Vec<Wall> = outline
        .iter()
        .flat_map(|points| {
            let next = points.iter().cycle().skip(1);
            points
                .iter()
                .zip(next)
                .filter_map(|(&a, &b)| wall(camera, &yaw, a, b))
        })
        .collect();
    walls.sort_by(|a, b| a.depth.total_cmp(&b.depth));
    for wall in walls {
        let [r, g, b] = CHARRED_EDGE.map(|c| (c as f32 * wall.brightness).round() as u8);
        let paint = paint_rgb([r, g, b]);
        pixmap.fill_path(
            &wall.path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        // A hairline in the same colour hides the anti-aliasing seams between neighbouring walls.
        let seam = Stroke {
            width: 0.5,
            ..Stroke::default()
        };
        pixmap.stroke_path(&wall.path, &paint, &seam, Transform::identity(), None);
    }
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
    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(corners[0].x, corners[0].y);
    for corner in &corners[1..] {
        builder.line_to(corner.x, corner.y);
    }
    builder.close();
    let depth = corners[0].y.max(corners[1].y);
    Some(Wall {
        path: builder.finish()?,
        depth,
        brightness,
    })
}

/// Draws the charred rims, engraves, scores and slits on the top face, clipped to the material.
fn draw_on_top(
    pixmap: &mut Pixmap,
    camera: &Camera,
    sheet: &Sheet,
    material: &Path,
    outline: &[Polyline],
) {
    let Some(mut mask) = Mask::new(pixmap.width(), pixmap.height()) else {
        return;
    };
    mask.fill_path(material, FillRule::EvenOdd, true, camera.top);

    let rim = Stroke {
        width: RIM_PX,
        ..Stroke::default()
    };
    if let Some(edges) = polygon_path(outline).and_then(|path| path.transform(camera.top)) {
        pixmap.stroke_path(
            &edges,
            &paint(RIM),
            &rim,
            Transform::identity(),
            Some(&mask),
        );
    }
    for engrave in &sheet.engraves {
        pixmap.fill_path(
            &engrave.path,
            &paint_rgb(ENGRAVE),
            engrave.rule,
            camera.top,
            Some(&mask),
        );
    }
    let line = Stroke {
        width: camera.line_px(),
        ..Stroke::default()
    };
    let lines = [
        (subpath_path(&sheet.scores), SCORE),
        (polyline_path(&sheet.slits), SLIT),
    ];
    for (path, colour) in lines {
        let Some(path) = path.and_then(|path| path.transform(camera.top)) else {
            continue;
        };
        pixmap.stroke_path(
            &path,
            &paint_rgb(colour),
            &line,
            Transform::identity(),
            Some(&mask),
        );
    }
}

fn paint_rgb([r, g, b]: [u8; 3]) -> Paint<'static> {
    paint([r, g, b, 0xff])
}

fn paint([r, g, b, a]: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(r, g, b, a));
    paint.anti_alias = true;
    paint
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_svg(svg: &str, size_px: u32) -> Pixmap {
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        render(
            &Sheet::from_tree(&tree, &crate::config::Config::default()),
            3.0,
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
        assert!(
            pixmap.width().max(pixmap.height()).abs_diff(256) <= 1,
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
        assert_eq!(centre.red(), ENGRAVE[0]);
    }

    #[test]
    fn empty_sheets_are_an_error() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50mm" height="50mm" viewBox="0 0 50 50">
            <rect x="0" y="0" width="50" height="50" fill="none" stroke="#b0b0b0" stroke-width="0.1"/>
        </svg>"##;
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        assert!(matches!(
            render(
                &Sheet::from_tree(&tree, &crate::config::Config::default()),
                3.0,
                128
            ),
            Err(Error::Empty)
        ));
    }
}
