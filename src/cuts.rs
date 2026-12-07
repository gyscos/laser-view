//! Cut lines joined into the loops that enclose parts and holes.
//!
//! Every cut is added as straight segments between vertices; points closer than the join
//! tolerance share a vertex, so outlines written as separate segments, with small gaps, duplicate
//! segments or shared edges between neighbouring parts all form one graph. Branches that enclose
//! nothing are slits, and the faces of what remains are the loops.

use std::collections::HashMap;

use tiny_skia::{Point, Rect};

use crate::sheet::{Closure, PX_PER_MM, Polyline};

/// Distance under which two cut points are the same vertex, in SVG pixels (0.1 mm): the beam cuts
/// through a narrower gap.
pub const JOIN_TOLERANCE_PX: f32 = 0.1 * PX_PER_MM;

type Vertex = usize;
/// Cell of the grid that finds nearby vertices, its side the join tolerance.
type Cell = [i64; 2];

/// Cut lines as a graph of straight segments.
#[derive(Default)]
pub struct Cuts {
    points: Vec<Point>,
    grid: HashMap<Cell, Vec<Vertex>>,
    /// Segments as their two vertices, smaller first; may hold duplicates until joined.
    segments: Vec<[Vertex; 2]>,
}

/// Cut lines sorted by what they do to the sheet.
pub struct Joined {
    /// Faces of the cut graph: the material is their even-odd interior.
    pub loops: Vec<Polyline>,
    /// Segments that enclose nothing, such as living hinge slits.
    pub slits: Vec<Polyline>,
}

impl Cuts {
    /// Adds a cut along `points`, back to the first one if `closure` is closed.
    pub fn add(&mut self, points: &[Point], closure: Closure) {
        let vertices: Vec<Vertex> = points.iter().map(|point| self.vertex(*point)).collect();
        let closing = match closure {
            Closure::Closed => vertices.last().zip(vertices.first()),
            Closure::Open => None,
        };
        let pairs = vertices.windows(2).map(|pair| (&pair[0], &pair[1]));
        for (&a, &b) in pairs.chain(closing) {
            if a != b {
                self.segments.push([a.min(b), a.max(b)]);
            }
        }
    }

    /// The vertex within the join tolerance of `point`, nearest first, or a new one.
    fn vertex(&mut self, point: Point) -> Vertex {
        let [x, y] = cell(point);
        let neighbours = (x - 1..=x + 1).flat_map(|x| (y - 1..=y + 1).map(move |y| [x, y]));
        let nearest = neighbours
            .filter_map(|cell| self.grid.get(&cell))
            .flatten()
            .map(|&vertex| Near {
                vertex,
                distance: self.points[vertex].distance(point),
            })
            .filter(|near| near.distance < JOIN_TOLERANCE_PX)
            .min_by(|a, b| a.distance.total_cmp(&b.distance));
        if let Some(near) = nearest {
            return near.vertex;
        }
        let vertex = self.points.len();
        self.points.push(point);
        self.grid.entry([x, y]).or_default().push(vertex);
        vertex
    }

    /// Splits the cuts into the loops of their faces and the slits that enclose nothing.
    pub fn join(mut self) -> Joined {
        self.segments.sort_unstable();
        self.segments.dedup();
        let mut graph = Graph::new(&self.points, &self.segments);
        let slits = graph.prune_branches();
        let mut loops = graph.faces();
        loops.retain(|face| encloses_material(face));
        Joined { loops, slits }
    }
}

struct Near {
    vertex: Vertex,
    distance: f32,
}

fn cell(point: Point) -> Cell {
    [
        (point.x / JOIN_TOLERANCE_PX).floor() as i64,
        (point.y / JOIN_TOLERANCE_PX).floor() as i64,
    ]
}

/// The cut segments as an undirected graph.
struct Graph<'a> {
    points: &'a [Point],
    /// Neighbours of each vertex.
    neighbours: Vec<Vec<Vertex>>,
}

impl<'a> Graph<'a> {
    fn new(points: &'a [Point], segments: &[[Vertex; 2]]) -> Self {
        let mut neighbours = vec![Vec::new(); points.len()];
        for &[a, b] in segments {
            neighbours[a].push(b);
            neighbours[b].push(a);
        }
        Self { points, neighbours }
    }

    /// Removes the segments that lead to a dead end, repeatedly, and returns them.
    fn prune_branches(&mut self) -> Vec<Polyline> {
        let mut slits = Vec::new();
        let mut dead_ends: Vec<Vertex> = (0..self.points.len())
            .filter(|&vertex| self.neighbours[vertex].len() == 1)
            .collect();
        while let Some(vertex) = dead_ends.pop() {
            let Some(other) = self.neighbours[vertex].pop() else {
                continue;
            };
            let back = &mut self.neighbours[other];
            if let Some(index) = back.iter().position(|&v| v == vertex) {
                back.swap_remove(index);
            }
            if back.len() == 1 {
                dead_ends.push(other);
            }
            slits.push(vec![self.points[vertex], self.points[other]]);
        }
        slits
    }

    /// The boundary of every face of each connected part of the graph, except the outer one.
    fn faces(&mut self) -> Vec<Polyline> {
        self.sort_by_angle();
        let position: HashMap<[Vertex; 2], usize> = self
            .neighbours
            .iter()
            .enumerate()
            .flat_map(|(vertex, neighbours)| {
                neighbours
                    .iter()
                    .enumerate()
                    .map(move |(index, &other)| ([vertex, other], index))
            })
            .collect();
        let component = self.components();
        let mut visited: Vec<Vec<bool>> = self
            .neighbours
            .iter()
            .map(|neighbours| vec![false; neighbours.len()])
            .collect();
        let mut faces: Vec<Face> = Vec::new();
        for start in 0..self.points.len() {
            for index in 0..self.neighbours[start].len() {
                if visited[start][index] {
                    continue;
                }
                let walk = self.walk(start, index, &position, &mut visited);
                faces.push(Face {
                    area: signed_area(&walk),
                    component: component[start],
                    points: walk,
                });
            }
        }
        drop_outer_faces(faces)
    }

    fn sort_by_angle(&mut self) {
        for (vertex, neighbours) in self.neighbours.iter_mut().enumerate() {
            let centre = self.points[vertex];
            let angle = |other: &Vertex| {
                let direction = self.points[*other] - centre;
                direction.y.atan2(direction.x)
            };
            neighbours.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
        }
    }

    /// Follows a face from the segment leaving `start` towards its neighbour number `index`,
    /// turning at each vertex onto the next segment around it, until it comes back.
    fn walk(
        &self,
        start: Vertex,
        index: usize,
        position: &HashMap<[Vertex; 2], usize>,
        visited: &mut [Vec<bool>],
    ) -> Polyline {
        let mut points = Vec::new();
        let mut from = start;
        let mut index = index;
        while !visited[from][index] {
            visited[from][index] = true;
            points.push(self.points[from]);
            let to = self.neighbours[from][index];
            let arrival = position[&[to, from]];
            let count = self.neighbours[to].len();
            index = (arrival + count - 1) % count;
            from = to;
        }
        points
    }

    /// The connected part of the graph each vertex belongs to, numbered from zero.
    fn components(&self) -> Vec<usize> {
        let mut component = vec![usize::MAX; self.points.len()];
        let mut count = 0;
        for start in 0..self.points.len() {
            if component[start] != usize::MAX {
                continue;
            }
            let mut stack = vec![start];
            component[start] = count;
            while let Some(vertex) = stack.pop() {
                for &other in &self.neighbours[vertex] {
                    if component[other] == usize::MAX {
                        component[other] = count;
                        stack.push(other);
                    }
                }
            }
            count += 1;
        }
        component
    }
}

struct Face {
    points: Polyline,
    /// Signed area in square SVG pixels.
    area: f32,
    component: usize,
}

/// The faces without the outer face of each connected part: the one enclosing the largest area.
fn drop_outer_faces(faces: Vec<Face>) -> Vec<Polyline> {
    let mut outer: HashMap<usize, usize> = HashMap::new();
    for (index, face) in faces.iter().enumerate() {
        let largest = outer.entry(face.component).or_insert(index);
        if face.area.abs() > faces[*largest].area.abs() {
            *largest = index;
        }
    }
    faces
        .into_iter()
        .enumerate()
        .filter(|(index, face)| outer.get(&face.component) != Some(index))
        .map(|(_, face)| face.points)
        .collect()
}

/// Whether a loop is wider than the beam both ways. Its net area is no test: the lobes of a
/// figure eight cancel out.
fn encloses_material(points: &[Point]) -> bool {
    Rect::from_points(points)
        .is_some_and(|bounds| bounds.width().min(bounds.height()) >= JOIN_TOLERANCE_PX)
}

/// Signed area enclosed by a closed polyline, in square SVG pixels.
fn signed_area(points: &[Point]) -> f32 {
    let next = points.iter().cycle().skip(1);
    let twice_area: f32 = points
        .iter()
        .zip(next)
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum();
    twice_area / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mm(x: f32, y: f32) -> Point {
        Point::from_xy(x * PX_PER_MM, y * PX_PER_MM)
    }

    fn area_mm2(points: &[Point]) -> f32 {
        signed_area(points).abs() / (PX_PER_MM * PX_PER_MM)
    }

    fn square(x: f32, y: f32, side: f32) -> Vec<Point> {
        vec![
            mm(x, y),
            mm(x + side, y),
            mm(x + side, y + side),
            mm(x, y + side),
        ]
    }

    fn lines(cuts: &mut Cuts, points: &[Point]) {
        let next = points.iter().cycle().skip(1);
        for (a, b) in points.iter().zip(next) {
            cuts.add(&[*a, *b], Closure::Open);
        }
    }

    #[test]
    fn duplicate_segments_count_once() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 10.0));
        lines(&mut cuts, &square(0.0, 0.0, 10.0));
        cuts.add(&square(0.0, 0.0, 10.0), Closure::Closed);
        let joined = cuts.join();
        let [part] = joined.loops.as_slice() else {
            panic!("expected one loop, got {}", joined.loops.len())
        };
        assert!((area_mm2(part) - 100.0).abs() < 0.1);
        assert!(joined.slits.is_empty());
    }

    #[test]
    fn near_duplicates_count_once() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 10.0), Closure::Closed);
        let shifted: Vec<Point> = square(0.0, 0.0, 10.0)
            .into_iter()
            .map(|p| Point::from_xy(p.x + 0.01, p.y - 0.01))
            .collect();
        cuts.add(&shifted, Closure::Closed);
        assert_eq!(cuts.join().loops.len(), 1);
    }

    #[test]
    fn branches_are_slits() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 10.0));
        cuts.add(&[mm(10.0, 10.0), mm(20.0, 20.0)], Closure::Open);
        cuts.add(&[mm(3.0, 5.0), mm(7.0, 5.0)], Closure::Open);
        let joined = cuts.join();
        assert_eq!(joined.loops.len(), 1);
        assert_eq!(joined.slits.len(), 2);
    }

    #[test]
    fn neighbours_sharing_an_edge_are_two_parts() {
        let mut cuts = Cuts::default();
        // Common-line cutting: the shared edge is cut once, split at the corners.
        cuts.add(&[mm(0.0, 0.0), mm(10.0, 0.0), mm(20.0, 0.0)], Closure::Open);
        cuts.add(
            &[mm(20.0, 0.0), mm(20.0, 10.0), mm(10.0, 10.0)],
            Closure::Open,
        );
        cuts.add(
            &[mm(10.0, 10.0), mm(0.0, 10.0), mm(0.0, 0.0)],
            Closure::Open,
        );
        cuts.add(&[mm(10.0, 0.0), mm(10.0, 10.0)], Closure::Open);
        let joined = cuts.join();
        assert_eq!(joined.loops.len(), 2);
        for part in &joined.loops {
            assert!((area_mm2(part) - 100.0).abs() < 0.1);
        }
    }

    #[test]
    fn parts_touching_at_a_corner_stay_two() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 10.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        let joined = cuts.join();
        assert_eq!(joined.loops.len(), 2);
    }

    #[test]
    fn short_segments_still_join() {
        let mut cuts = Cuts::default();
        // A corner rounded by many segments shorter than the join tolerance.
        let corner: Vec<Point> = (0..=8)
            .map(|i| {
                let angle = std::f32::consts::FRAC_PI_2 * i as f32 / 8.0;
                mm(10.0 + 0.5 * angle.sin(), 0.5 - 0.5 * angle.cos())
            })
            .collect();
        for pair in corner.windows(2) {
            cuts.add(pair, Closure::Open);
        }
        cuts.add(
            &[mm(10.5, 0.5), mm(10.5, 10.0), mm(0.0, 10.0)],
            Closure::Open,
        );
        cuts.add(&[mm(0.0, 10.0), mm(0.0, 0.0), mm(10.0, 0.0)], Closure::Open);
        let joined = cuts.join();
        assert_eq!(joined.loops.len(), 1);
        assert!(joined.slits.is_empty());
    }

    #[test]
    fn crossed_loops_are_kept() {
        let mut cuts = Cuts::default();
        let bow_tie = [mm(0.0, 0.0), mm(10.0, 10.0), mm(10.0, 0.0), mm(0.0, 10.0)];
        cuts.add(&bow_tie, Closure::Closed);
        assert_eq!(cuts.join().loops.len(), 1);
    }

    #[test]
    fn a_hole_is_its_own_loop() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        let mut areas: Vec<f32> = cuts.join().loops.iter().map(|l| area_mm2(l)).collect();
        areas.sort_by(f32::total_cmp);
        assert!((areas[0] - 100.0).abs() < 0.1 && (areas[1] - 900.0).abs() < 0.1);
    }
}
