//! Cut lines joined into the regions of material they leave.
//!
//! Every cut is added as straight segments between vertices. Points closer than the join
//! tolerance share a vertex, segments are split where they cross or where a vertex lies on them,
//! and duplicates collapse, so the cuts form a planar graph however the outlines were written.
//! Branches that enclose nothing are slits. Each face of the graph is material when an odd number
//! of cut lines separates it from the outside: one for a part, two for a hole in it, three for a
//! part inside that hole. An edge drawn by two different closed cuts does not count, as in the
//! even-odd rule: a rectangle drawn on the edge of an outline is a notch, not a second part. A
//! cut drawn twice the same way counts once.

use std::collections::{HashMap, HashSet, VecDeque};

use tiny_skia::{Point, Rect};

use crate::sheet::{Closure, PX_PER_MM, Polyline};

/// Distance under which two cut points are the same vertex, or a vertex lies on a segment, in SVG
/// pixels (0.1 mm): the beam cuts through a narrower gap.
pub const JOIN_TOLERANCE_PX: f32 = 0.1 * PX_PER_MM;
/// Cells along the larger side of the grids that find nearby segments and faces.
const GRID_CELLS: f32 = 256.0;
/// Most grid entries, segment pairs and point-in-face steps joining may take: it bounds the time
/// joining takes, far above what real sheets need.
const MAX_WORK: usize = 20_000_000;

/// A straight cut between two points, in SVG pixels.
pub type Segment = [Point; 2];
type Vertex = usize;
type Face = usize;
/// Cell of a grid, as integer coordinates.
type Cell = [i64; 2];

/// Joining the cuts would take too long.
#[derive(Debug)]
pub struct TooComplex;

/// Cut lines as a graph of straight segments.
#[derive(Default)]
pub struct Cuts {
    points: Vec<Point>,
    /// The vertices, on a grid whose cells are the join tolerance wide.
    vertex_grid: HashMap<Cell, Vec<Vertex>>,
    /// Segments as their two vertices, smaller first; may hold duplicates until joined.
    segments: Vec<[Vertex; 2]>,
    /// The segments of each cut as drawn.
    drawn: Vec<Drawn>,
}

/// One cut as drawn, as its segments.
struct Drawn {
    segments: Vec<[Vertex; 2]>,
    closure: Closure,
}

/// What the cuts do to the sheet.
pub struct Joined {
    /// Loops whose non-zero winding interior is the material: each goes once around a region,
    /// one way to add it and the other way to take it away.
    pub material: Vec<Polyline>,
    /// Cut edges with material on one side only, where walls stand.
    pub walls: Vec<Segment>,
    /// Cut lines through the material: slits, and edges between neighbouring parts.
    pub slits: Vec<Segment>,
    /// Every cut edge, slits included.
    pub edges: Vec<Segment>,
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
        let segments: Vec<[Vertex; 2]> = pairs
            .chain(closing)
            .filter(|(a, b)| a != b)
            .map(|(&a, &b)| edge_key(a, b))
            .collect();
        self.segments.extend(&segments);
        self.drawn.push(Drawn { segments, closure });
    }

    /// The vertex nearest `point` within the join tolerance, or a new one.
    fn vertex(&mut self, point: Point) -> Vertex {
        let cell = grid_cell(point, Point::zero(), JOIN_TOLERANCE_PX);
        let nearest = neighbourhood(cell)
            .filter_map(|cell| self.vertex_grid.get(&cell))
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
        self.vertex_grid.entry(cell).or_default().push(vertex);
        vertex
    }

    /// Sorts the cuts into material, walls and slits.
    pub fn join(mut self) -> Result<Joined, TooComplex> {
        let mut work = Work::default();
        let planar = self.planarize(&mut work)?;
        let flips = self.flipping_edges(&planar.pieces_of);
        let mut graph = Graph::new(&self.points, &planar.segments);
        let pruned = graph.prune_branches();
        let faces = graph.faces();
        let is_material = faces.classify(&graph, &flips, &mut work)?;
        let edges = graph.edges(&faces, &is_material);
        let mut slits = pruned.clone();
        slits.extend(edges.slits);
        let mut all = edges.all;
        all.extend(pruned);
        Ok(Joined {
            material: faces.material(&is_material),
            walls: edges.walls,
            slits,
            edges: all,
        })
    }

    /// The segments split wherever they cross or a vertex lies on them, without duplicates.
    fn planarize(&mut self, work: &mut Work) -> Result<Planar, TooComplex> {
        self.segments.sort_unstable();
        self.segments.dedup();
        let Some(bounds) = Rect::from_points(&self.points) else {
            return Ok(Planar {
                segments: Vec::new(),
                pieces_of: HashMap::new(),
            });
        };
        let grid = Grid {
            origin: Point::from_xy(bounds.left(), bounds.top()),
            cell_px: (bounds.width().max(bounds.height()) / GRID_CELLS).max(JOIN_TOLERANCE_PX),
        };
        let mut cells: HashMap<Cell, Vec<usize>> = HashMap::new();
        for (index, segment) in self.segments.iter().enumerate() {
            let [start, end] = segment.map(|vertex| self.points[vertex]);
            let covered = cells_along(start, end, &grid);
            work.add(covered.len())?;
            for cell in covered {
                cells.entry(cell).or_default().push(index);
            }
        }
        let mut keys: Vec<Cell> = cells.keys().copied().collect();
        keys.sort_unstable();

        let mut splits: Vec<Vec<Vertex>> = vec![Vec::new(); self.segments.len()];
        for key in &keys {
            let list = &cells[key];
            for (i, &first) in list.iter().enumerate() {
                work.add(list.len() - i - 1)?;
                for &second in &list[i + 1..] {
                    self.split_at_crossing(first, second, *key, &grid, &mut splits);
                }
            }
        }
        // The vertices, including those made at crossings, split the segments they lie on: the
        // neighbouring cells hold every segment within the join tolerance of a vertex.
        for vertex in 0..self.points.len() {
            let around = neighbourhood(grid.cell(self.points[vertex]));
            for list in around.filter_map(|cell| cells.get(&cell)) {
                work.add(list.len())?;
                for &index in list {
                    if self.lies_inside(vertex, self.segments[index]) {
                        splits[index].push(vertex);
                    }
                }
            }
        }

        let mut pieces_of = HashMap::with_capacity(self.segments.len());
        for (index, &[a, b]) in self.segments.iter().enumerate() {
            let mut inner = std::mem::take(&mut splits[index]);
            let (start, end) = (self.points[a], self.points[b]);
            let along = |vertex: &Vertex| projection(self.points[*vertex], start, end);
            inner.sort_by(|x, y| along(x).total_cmp(&along(y)));
            inner.dedup();
            let mut pieces = Vec::with_capacity(inner.len() + 1);
            let mut previous = a;
            for vertex in inner.into_iter().chain([b]) {
                if vertex != previous {
                    pieces.push(edge_key(previous, vertex));
                    previous = vertex;
                }
            }
            pieces_of.insert([a, b], pieces);
        }
        let mut segments: Vec<[Vertex; 2]> = pieces_of.values().flatten().copied().collect();
        segments.sort_unstable();
        segments.dedup();
        Ok(Planar {
            segments,
            pieces_of,
        })
    }

    /// The planar edges crossing which goes from material to empty space or back: those drawn
    /// an odd number of times by the distinct closed cuts, and those only open cuts draw.
    fn flipping_edges(&self, pieces_of: &PiecesOf) -> HashSet<[Vertex; 2]> {
        let mut loops: HashSet<Vec<[Vertex; 2]>> = HashSet::new();
        let mut open: HashSet<[Vertex; 2]> = HashSet::new();
        for drawn in &self.drawn {
            let edges = drawn
                .segments
                .iter()
                .flat_map(|segment| pieces_of[segment].iter().copied());
            match drawn.closure {
                Closure::Open => open.extend(edges),
                Closure::Closed => {
                    let mut edges: Vec<[Vertex; 2]> = edges.collect();
                    edges.sort_unstable();
                    loops.insert(odd_edges(edges));
                }
            }
        }
        let mut count: HashMap<[Vertex; 2], usize> = HashMap::new();
        for edge in loops.iter().flatten() {
            *count.entry(*edge).or_default() += 1;
        }
        let only_open = open.into_iter().filter(|edge| !count.contains_key(edge));
        count
            .iter()
            .filter(|(_, count)| *count % 2 == 1)
            .map(|(edge, _)| *edge)
            .chain(only_open)
            .collect()
    }

    /// Splits the segments numbered `first` and `second` where they cross, if that is in or next
    /// to `cell`: a pair of segments shares several cells but crosses in one, or on the boundary
    /// between two, where both find the same vertex.
    fn split_at_crossing(
        &mut self,
        first: usize,
        second: usize,
        cell: Cell,
        grid: &Grid,
        splits: &mut [Vec<Vertex>],
    ) {
        let first_ends = self.segments[first];
        let second_ends = self.segments[second];
        if first_ends.iter().any(|vertex| second_ends.contains(vertex)) {
            return;
        }
        let [a, b] = first_ends.map(|vertex| self.points[vertex]);
        let [c, d] = second_ends.map(|vertex| self.points[vertex]);
        let Some(point) = crossing(a, b, c, d) else {
            return;
        };
        if !grid.is_near(cell, point) {
            return;
        }
        let vertex = self.vertex(point);
        for index in [first, second] {
            if !self.segments[index].contains(&vertex) {
                splits[index].push(vertex);
            }
        }
    }

    /// Whether `vertex` lies on `segment` within the join tolerance, away from its ends.
    fn lies_inside(&self, vertex: Vertex, segment: [Vertex; 2]) -> bool {
        if segment.contains(&vertex) {
            return false;
        }
        let point = self.points[vertex];
        let [start, end] = segment.map(|v| self.points[v]);
        let along = projection(point, start, end);
        if along <= 0.0 || along >= 1.0 {
            return false;
        }
        let foot = Point::from_xy(
            start.x + (end.x - start.x) * along,
            start.y + (end.y - start.y) * along,
        );
        foot.distance(point) < JOIN_TOLERANCE_PX
    }
}

struct Near {
    vertex: Vertex,
    distance: f32,
}

/// The planar pieces of each segment, by its two vertices.
type PiecesOf = HashMap<[Vertex; 2], Vec<[Vertex; 2]>>;

/// The cuts split into a planar graph.
struct Planar {
    segments: Vec<[Vertex; 2]>,
    pieces_of: PiecesOf,
}

/// The edges of a sorted list that appear an odd number of times: a closed cut that goes back
/// over an edge leaves it.
fn odd_edges(sorted: Vec<[Vertex; 2]>) -> Vec<[Vertex; 2]> {
    let mut odd: Vec<[Vertex; 2]> = Vec::with_capacity(sorted.len());
    for edge in sorted {
        if odd.last() == Some(&edge) {
            odd.pop();
        } else {
            odd.push(edge);
        }
    }
    odd
}

/// A count of steps that fails past `MAX_WORK`.
#[derive(Default)]
struct Work {
    steps: usize,
}

impl Work {
    fn add(&mut self, steps: usize) -> Result<(), TooComplex> {
        self.steps += steps;
        if self.steps > MAX_WORK {
            return Err(TooComplex);
        }
        Ok(())
    }
}

fn edge_key(a: Vertex, b: Vertex) -> [Vertex; 2] {
    [a.min(b), a.max(b)]
}

fn grid_cell(point: Point, origin: Point, size_px: f32) -> Cell {
    [
        ((point.x - origin.x) / size_px).floor() as i64,
        ((point.y - origin.y) / size_px).floor() as i64,
    ]
}

/// The cell and its eight neighbours.
fn neighbourhood([x, y]: Cell) -> impl Iterator<Item = Cell> {
    (x - 1..=x + 1).flat_map(move |x| (y - 1..=y + 1).map(move |y| [x, y]))
}

/// Progress of a segment across the grid lines of one axis, as fractions of its length.
struct Axis {
    step: i64,
    next: f32,
    increment: f32,
}

impl Axis {
    /// The axis along which a segment moves `delta` from `start`, in the cell numbered `cell`
    /// of a grid starting at `origin`.
    fn new(delta: f32, start: f32, cell: i64, origin: f32, size_px: f32) -> Self {
        let step = if delta > 0.0 { 1 } else { -1 };
        if delta == 0.0 {
            return Self {
                step,
                next: f32::INFINITY,
                increment: f32::INFINITY,
            };
        }
        let boundary = origin + (cell + i64::from(delta > 0.0)) as f32 * size_px;
        Self {
            step,
            next: (boundary - start) / delta,
            increment: size_px / delta.abs(),
        }
    }
}

/// A grid of square cells.
struct Grid {
    origin: Point,
    cell_px: f32,
}

impl Grid {
    fn cell(&self, point: Point) -> Cell {
        grid_cell(point, self.origin, self.cell_px)
    }

    /// Whether `point` lies in `cell` or within the join tolerance of it.
    fn is_near(&self, [x, y]: Cell, point: Point) -> bool {
        let left = self.origin.x + x as f32 * self.cell_px - JOIN_TOLERANCE_PX;
        let top = self.origin.y + y as f32 * self.cell_px - JOIN_TOLERANCE_PX;
        let size = self.cell_px + 2.0 * JOIN_TOLERANCE_PX;
        (left..left + size).contains(&point.x) && (top..top + size).contains(&point.y)
    }
}

/// The cells the segment from `start` to `end` passes through.
fn cells_along(start: Point, end: Point, grid: &Grid) -> Vec<Cell> {
    let [mut x, mut y] = grid.cell(start);
    let [end_x, end_y] = grid.cell(end);
    let steps = (end_x - x).unsigned_abs() + (end_y - y).unsigned_abs();
    let (origin, size_px) = (grid.origin, grid.cell_px);
    let mut along_x = Axis::new(end.x - start.x, start.x, x, origin.x, size_px);
    let mut along_y = Axis::new(end.y - start.y, start.y, y, origin.y, size_px);
    let mut cells = vec![[x, y]];
    for _ in 0..steps {
        if along_x.next < along_y.next {
            x += along_x.step;
            along_x.next += along_x.increment;
        } else {
            y += along_y.step;
            along_y.next += along_y.increment;
        }
        cells.push([x, y]);
    }
    cells
}

/// Where the projection of `point` falls on the line from `start` (0) to `end` (1).
fn projection(point: Point, start: Point, end: Point) -> f32 {
    let direction = end - start;
    let length_squared = direction.x * direction.x + direction.y * direction.y;
    ((point.x - start.x) * direction.x + (point.y - start.y) * direction.y) / length_squared
}

/// The point where the segments `a`–`b` and `c`–`d` cross, away from their ends.
fn crossing(a: Point, b: Point, c: Point, d: Point) -> Option<Point> {
    let r = b - a;
    let s = d - c;
    let denominator = r.x * s.y - r.y * s.x;
    if denominator == 0.0 {
        return None;
    }
    let ac = c - a;
    let t = (ac.x * s.y - ac.y * s.x) / denominator;
    let u = (ac.x * r.y - ac.y * r.x) / denominator;
    let inside = |value: f32| value > 0.0 && value < 1.0;
    (inside(t) && inside(u)).then(|| Point::from_xy(a.x + r.x * t, a.y + r.y * t))
}

/// The cut segments as an undirected graph.
struct Graph<'a> {
    points: &'a [Point],
    /// Neighbours of each vertex, by angle around it.
    neighbours: Vec<Vec<Vertex>>,
}

/// A neighbour and its direction from a vertex.
struct Around {
    angle: f32,
    vertex: Vertex,
}

/// The cut edges sorted by the material on their two sides.
struct Edges {
    walls: Vec<Segment>,
    slits: Vec<Segment>,
    all: Vec<Segment>,
}

impl<'a> Graph<'a> {
    fn new(points: &'a [Point], segments: &[[Vertex; 2]]) -> Self {
        let mut neighbours = vec![Vec::new(); points.len()];
        for &[a, b] in segments {
            neighbours[a].push(b);
            neighbours[b].push(a);
        }
        for (vertex, list) in neighbours.iter_mut().enumerate() {
            let centre = points[vertex];
            let mut by_angle: Vec<Around> = list
                .iter()
                .map(|&other| {
                    let direction = points[other] - centre;
                    Around {
                        angle: direction.y.atan2(direction.x),
                        vertex: other,
                    }
                })
                .collect();
            by_angle.sort_by(|a, b| a.angle.total_cmp(&b.angle));
            *list = by_angle.into_iter().map(|around| around.vertex).collect();
        }
        Self { points, neighbours }
    }

    /// Removes the segments that lead to a dead end, repeatedly, and returns them.
    fn prune_branches(&mut self) -> Vec<Segment> {
        let mut degree: Vec<usize> = self.neighbours.iter().map(Vec::len).collect();
        let mut removed: HashSet<[Vertex; 2]> = HashSet::new();
        let mut dead_ends: Vec<Vertex> = (0..self.points.len())
            .filter(|&vertex| degree[vertex] == 1)
            .collect();
        let mut slits = Vec::new();
        while let Some(vertex) = dead_ends.pop() {
            if degree[vertex] != 1 {
                continue;
            }
            let other = *self.neighbours[vertex]
                .iter()
                .find(|&&other| !removed.contains(&edge_key(vertex, other)))
                .expect("a vertex of degree one has one remaining neighbour");
            removed.insert(edge_key(vertex, other));
            degree[vertex] = 0;
            degree[other] -= 1;
            if degree[other] == 1 {
                dead_ends.push(other);
            }
            slits.push([self.points[vertex], self.points[other]]);
        }
        for (vertex, list) in self.neighbours.iter_mut().enumerate() {
            list.retain(|&other| !removed.contains(&edge_key(vertex, other)));
        }
        slits
    }

    /// Traces every face, turning at each vertex onto the next segment around it.
    fn faces(&self) -> Faces {
        let position: HashMap<[Vertex; 2], usize> = self
            .neighbours
            .iter()
            .enumerate()
            .flat_map(|(vertex, list)| {
                list.iter()
                    .enumerate()
                    .map(move |(index, &other)| ([vertex, other], index))
            })
            .collect();
        let component = self.components();
        let mut of_edge: Vec<Vec<Face>> = self
            .neighbours
            .iter()
            .map(|list| vec![usize::MAX; list.len()])
            .collect();
        let mut list: Vec<FaceLoop> = Vec::new();
        for start in 0..self.points.len() {
            for first in 0..self.neighbours[start].len() {
                if of_edge[start][first] != usize::MAX {
                    continue;
                }
                let face = list.len();
                let mut points = Vec::new();
                let mut from = start;
                let mut index = first;
                while of_edge[from][index] == usize::MAX {
                    of_edge[from][index] = face;
                    points.push(self.points[from]);
                    let to = self.neighbours[from][index];
                    let arrival = position[&[to, from]];
                    let count = self.neighbours[to].len();
                    index = (arrival + count - 1) % count;
                    from = to;
                }
                list.push(FaceLoop {
                    area: signed_area(&points),
                    bounds: Rect::from_points(&points),
                    component: component[start],
                    points,
                });
            }
        }
        Faces {
            list,
            of_edge,
            position,
        }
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

    /// Every edge once, as a wall where material is on one side only and as a slit where it is
    /// on both.
    fn edges(&self, faces: &Faces, is_material: &[bool]) -> Edges {
        let mut edges = Edges {
            walls: Vec::new(),
            slits: Vec::new(),
            all: Vec::new(),
        };
        for (vertex, list) in self.neighbours.iter().enumerate() {
            for &other in list {
                if other < vertex {
                    continue;
                }
                let segment = [self.points[vertex], self.points[other]];
                let sides = faces.sides(vertex, other).map(|face| is_material[face]);
                edges.all.push(segment);
                match sides {
                    [true, true] => edges.slits.push(segment),
                    [true, false] | [false, true] => edges.walls.push(segment),
                    [false, false] => {}
                }
            }
        }
        edges
    }
}

/// An edge from one face to a neighbouring one.
#[derive(Clone, Copy)]
struct Crossing {
    face: Face,
    /// Whether material changes across it.
    flips: bool,
}

/// The boundary walk of one face.
struct FaceLoop {
    points: Polyline,
    /// Signed area in square SVG pixels.
    area: f32,
    bounds: Option<Rect>,
    component: usize,
}

/// The faces of the graph.
struct Faces {
    list: Vec<FaceLoop>,
    /// The face on the side of each directed edge, indexed like the neighbour lists.
    of_edge: Vec<Vec<Face>>,
    /// Index of each neighbour in the neighbour list of a vertex, by `[vertex, neighbour]`.
    position: HashMap<[Vertex; 2], usize>,
}

impl Faces {
    /// The faces on the two sides of the edge from `vertex` to `other`.
    fn sides(&self, vertex: Vertex, other: Vertex) -> [Face; 2] {
        [
            self.of_edge[vertex][self.position[&[vertex, other]]],
            self.of_edge[other][self.position[&[other, vertex]]],
        ]
    }

    /// Whether each face is material, from the cut lines between it and the outside.
    fn classify(
        &self,
        graph: &Graph,
        flips: &HashSet<[Vertex; 2]>,
        work: &mut Work,
    ) -> Result<Vec<bool>, TooComplex> {
        let outer = self.outer_faces();
        let relative = self.parity_in_components(graph, &outer, flips);
        let mut order: Vec<usize> = (0..outer.len()).collect();
        let outer_area = |component: &usize| self.list[outer[*component]].area.abs();
        order.sort_by(|a, b| outer_area(b).total_cmp(&outer_area(a)));
        let mut members: Vec<Vec<Face>> = vec![Vec::new(); outer.len()];
        for (face, face_loop) in self.list.iter().enumerate() {
            members[face_loop.component].push(face);
        }

        let bounds = self
            .list
            .iter()
            .filter_map(|face| face.bounds)
            .reduce(union);
        let mut is_material = vec![false; self.list.len()];
        let mut grid = FaceGrid::new(bounds);
        for component in order {
            // Connected parts share no vertex, so this point is strictly inside or outside the
            // faces of the others.
            let sample = self.list[outer[component]].points[0];
            let parent = grid.innermost(sample, &self.list, work)?;
            let around = parent.is_some_and(|face| is_material[face]);
            for &face in &members[component] {
                is_material[face] = around != relative[face];
                if face != outer[component] {
                    grid.insert(face, &self.list[face], work)?;
                }
            }
        }
        Ok(is_material)
    }

    /// The outer face of each connected part: the one enclosing the largest area.
    fn outer_faces(&self) -> Vec<Face> {
        let mut outer: Vec<Face> = Vec::new();
        for (face, face_loop) in self.list.iter().enumerate() {
            let component = face_loop.component;
            if outer.len() <= component {
                outer.resize(component + 1, face);
            }
            if face_loop.area.abs() > self.list[outer[component]].area.abs() {
                outer[component] = face;
            }
        }
        outer
    }

    /// Whether each face differs in material from the outer face of its connected part: whether
    /// an odd number of flipping edges lies on the shortest way between them.
    fn parity_in_components(
        &self,
        graph: &Graph,
        outer: &[Face],
        flips: &HashSet<[Vertex; 2]>,
    ) -> Vec<bool> {
        let mut across: Vec<Vec<Crossing>> = vec![Vec::new(); self.list.len()];
        for (vertex, list) in graph.neighbours.iter().enumerate() {
            for &other in list {
                let [left, right] = self.sides(vertex, other);
                if left != right {
                    across[left].push(Crossing {
                        face: right,
                        flips: flips.contains(&edge_key(vertex, other)),
                    });
                }
            }
        }
        let mut parity: Vec<Option<bool>> = vec![None; self.list.len()];
        let mut queue: VecDeque<Face> = outer.iter().copied().collect();
        for &face in outer {
            parity[face] = Some(false);
        }
        while let Some(face) = queue.pop_front() {
            let here = parity[face].expect("faces are queued once reached");
            for crossing in &across[face] {
                if parity[crossing.face].is_none() {
                    parity[crossing.face] = Some(here != crossing.flips);
                    queue.push_back(crossing.face);
                }
            }
        }
        parity
            .into_iter()
            .map(|parity| parity.expect("every face is reached from its outer face"))
            .collect()
    }

    /// The loops whose winding interior is the material: each face whose material differs from
    /// the region around its connected part, wound to add or take it away.
    fn material(&self, is_material: &[bool]) -> Vec<Polyline> {
        let outer = self.outer_faces();
        let mut material = Vec::new();
        for (face, face_loop) in self.list.iter().enumerate() {
            let outer_face = outer[face_loop.component];
            if face == outer_face || is_material[face] == is_material[outer_face] {
                continue;
            }
            let adds = is_material[face];
            let mut points = face_loop.points.clone();
            if (face_loop.area > 0.0) != adds {
                points.reverse();
            }
            material.push(points);
        }
        material
    }
}

/// The bounded faces placed so far, on a grid over all the cuts.
struct FaceGrid {
    grid: Grid,
    cells: HashMap<Cell, Vec<Face>>,
}

impl FaceGrid {
    fn new(bounds: Option<Rect>) -> Self {
        let grid = match bounds {
            Some(bounds) => Grid {
                origin: Point::from_xy(bounds.left(), bounds.top()),
                cell_px: (bounds.width().max(bounds.height()) / GRID_CELLS).max(JOIN_TOLERANCE_PX),
            },
            None => Grid {
                origin: Point::zero(),
                cell_px: JOIN_TOLERANCE_PX,
            },
        };
        Self {
            grid,
            cells: HashMap::new(),
        }
    }

    fn insert(
        &mut self,
        face: Face,
        face_loop: &FaceLoop,
        work: &mut Work,
    ) -> Result<(), TooComplex> {
        let Some(bounds) = face_loop.bounds else {
            return Ok(());
        };
        let corner = |x: f32, y: f32| self.grid.cell(Point::from_xy(x, y));
        let [left, top] = corner(bounds.left(), bounds.top());
        let [right, bottom] = corner(bounds.right(), bounds.bottom());
        work.add(((right - left + 1) * (bottom - top + 1)) as usize)?;
        for x in left..=right {
            for y in top..=bottom {
                self.cells.entry([x, y]).or_default().push(face);
            }
        }
        Ok(())
    }

    /// The smallest face placed so far that contains `point`.
    fn innermost(
        &self,
        point: Point,
        faces: &[FaceLoop],
        work: &mut Work,
    ) -> Result<Option<Face>, TooComplex> {
        let cell = self.grid.cell(point);
        let Some(candidates) = self.cells.get(&cell) else {
            return Ok(None);
        };
        let mut innermost: Option<Face> = None;
        for &face in candidates {
            let face_loop = &faces[face];
            let in_bounds = face_loop.bounds.is_some_and(|bounds| {
                (bounds.left()..=bounds.right()).contains(&point.x)
                    && (bounds.top()..=bounds.bottom()).contains(&point.y)
            });
            let is_smaller =
                innermost.is_none_or(|best| face_loop.area.abs() < faces[best].area.abs());
            if !(in_bounds && is_smaller) {
                continue;
            }
            work.add(face_loop.points.len())?;
            if contains(&face_loop.points, point) {
                innermost = Some(face);
            }
        }
        Ok(innermost)
    }
}

/// Whether the closed polyline encloses `point`, by the even-odd rule.
fn contains(points: &[Point], point: Point) -> bool {
    let previous = points.iter().cycle().skip(points.len() - 1);
    let mut inside = false;
    for (a, b) in points.iter().zip(previous) {
        if (a.y > point.y) != (b.y > point.y) {
            let x = a.x + (point.y - a.y) / (b.y - a.y) * (b.x - a.x);
            if point.x < x {
                inside = !inside;
            }
        }
    }
    inside
}

fn union(a: Rect, b: Rect) -> Rect {
    Rect::from_ltrb(
        a.left().min(b.left()),
        a.top().min(b.top()),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
    .expect("the union of two valid rectangles is valid")
}

/// Signed area enclosed by a closed polyline, in square SVG pixels.
fn signed_area(points: &[Point]) -> f32 {
    let Some(&origin) = points.first() else {
        return 0.0;
    };
    // Relative to the first point, for precision far from the SVG origin.
    let next = points.iter().cycle().skip(1);
    let twice_area: f32 = points
        .iter()
        .zip(next)
        .map(|(a, b)| {
            let (a, b) = (*a - origin, *b - origin);
            a.x * b.y - b.x * a.y
        })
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
        let joined = cuts.join().unwrap();
        let [part] = joined.material.as_slice() else {
            panic!("expected one loop, got {}", joined.material.len())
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
        assert_eq!(cuts.join().unwrap().material.len(), 1);
    }

    #[test]
    fn branches_are_slits() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 10.0));
        cuts.add(&[mm(10.0, 10.0), mm(20.0, 20.0)], Closure::Open);
        cuts.add(&[mm(3.0, 5.0), mm(7.0, 5.0)], Closure::Open);
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 1);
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
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 2);
        for part in &joined.material {
            assert!((area_mm2(part) - 100.0).abs() < 0.1);
        }
    }

    #[test]
    fn parts_touching_at_a_corner_stay_two() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 10.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 2);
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
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 1);
        assert!(joined.slits.is_empty());
    }

    #[test]
    fn crossed_loops_are_kept() {
        let mut cuts = Cuts::default();
        let bow_tie = [mm(0.0, 0.0), mm(10.0, 10.0), mm(10.0, 0.0), mm(0.0, 10.0)];
        cuts.add(&bow_tie, Closure::Closed);
        assert_eq!(cuts.join().unwrap().material.len(), 2, "two triangles");
    }

    #[test]
    fn a_hole_joined_to_its_outline_stays_a_hole() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        cuts.add(&[mm(0.0, 0.0), mm(10.0, 10.0)], Closure::Open);
        let joined = cuts.join().unwrap();
        let [ring] = joined.material.as_slice() else {
            panic!("expected one loop, got {}", joined.material.len())
        };
        assert!((signed_area(ring).abs() / (PX_PER_MM * PX_PER_MM) - 800.0).abs() < 0.1);
        assert_eq!(joined.slits.len(), 1, "the cut through the ring");
    }

    #[test]
    fn crossing_lines_split_a_part() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 10.0), Closure::Closed);
        cuts.add(&[mm(0.0, 0.0), mm(10.0, 10.0)], Closure::Open);
        cuts.add(&[mm(10.0, 0.0), mm(0.0, 10.0)], Closure::Open);
        assert_eq!(cuts.join().unwrap().material.len(), 4);
    }

    #[test]
    fn a_divider_ending_on_an_edge_splits_a_part() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 20.0), Closure::Closed);
        cuts.add(&[mm(10.0, 0.0), mm(10.0, 20.0)], Closure::Open);
        assert_eq!(cuts.join().unwrap().material.len(), 2);
    }

    #[test]
    fn parts_butted_along_part_of_an_edge_stay_two() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 20.0), Closure::Closed);
        cuts.add(&square(20.0, 0.0, 10.0), Closure::Closed);
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 2);
        assert_eq!(joined.slits.len(), 1, "the shared stretch of edge");
    }

    #[test]
    fn a_part_inside_a_hole_is_material() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(&square(5.0, 5.0, 20.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        let joined = cuts.join().unwrap();
        let mut areas: Vec<f32> = joined.material.iter().map(|l| signed_area(l)).collect();
        areas.sort_by(f32::total_cmp);
        let total: f32 = areas.iter().sum::<f32>() / (PX_PER_MM * PX_PER_MM);
        assert!((total - (900.0 - 400.0 + 100.0)).abs() < 0.1, "{total}");
    }

    #[test]
    fn a_rectangle_on_an_outline_edge_is_a_notch() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(10.0, 0.0), mm(20.0, 0.0), mm(20.0, 5.0), mm(10.0, 5.0)],
            Closure::Closed,
        );
        let joined = cuts.join().unwrap();
        let total: f32 =
            joined.material.iter().map(|l| signed_area(l)).sum::<f32>() / (PX_PER_MM * PX_PER_MM);
        assert!((total.abs() - (900.0 - 50.0)).abs() < 0.1, "{total}");
    }

    #[test]
    fn a_hole_is_its_own_loop() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(&square(10.0, 10.0, 10.0), Closure::Closed);
        let mut areas: Vec<f32> = cuts
            .join()
            .unwrap()
            .material
            .iter()
            .map(|l| area_mm2(l))
            .collect();
        areas.sort_by(f32::total_cmp);
        assert!((areas[0] - 100.0).abs() < 0.1 && (areas[1] - 900.0).abs() < 0.1);
    }
}
