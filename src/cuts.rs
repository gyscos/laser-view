//! Cut lines joined into the regions of material they leave.
//!
//! Every cut is added as straight segments between vertices. Points closer than the join
//! tolerance share a vertex, segments are split where they cross or where a vertex lies on them,
//! and duplicates collapse, so the cuts form a planar graph however the outlines were written.
//! Branches that enclose nothing are slits.
//!
//! The material changes across the edges of loops: the distinct closed cuts, compared by their
//! edges (open cuts meeting end to end close into one), and around the region open cuts outline
//! in each connected part: the faces reached from outside across open cuts, as a neighbour or a
//! tab drawn as lines. An edge on an even number of loops does not change it, as in the even-odd
//! rule: a rectangle drawn on the edge of an outline is a notch. Other open cuts divide the
//! material into pieces without changing it, like the lines of a jigsaw puzzle. Within what open
//! cuts outline, pieces and holes are told apart by size: a region less than half the size of
//! each piece around it is a hole.

use std::collections::{HashMap, HashSet, VecDeque};

use tiny_skia::{Point, Rect};

use crate::sheet::{Closure, PX_PER_MM, Polyline};

/// Distance under which two cut points are the same vertex, or a vertex lies on a segment, in SVG
/// pixels (0.1 mm): the beam cuts through a narrower gap.
pub const JOIN_TOLERANCE_PX: f32 = 0.1 * PX_PER_MM;
/// Fewest and most cells along a side of the grid that finds crossing segments; between the two,
/// twice the square root of the number of segments.
const MIN_SEGMENT_CELLS: f32 = 256.0;
const MAX_SEGMENT_CELLS: f32 = 4096.0;
/// Cells along a side of the grid that finds the face holding each connected part.
const FACE_CELLS: f32 = 256.0;
/// Most cells along a side of any grid over the whole drawing, which bounds the cells a segment
/// or face spans.
const MAX_GRID_CELLS: f32 = 4096.0;
/// Fraction of the points left out at each end when sizing the grids, so that a stray mark far
/// away does not make the cells large.
const GRID_OUTLIER_FRACTION: f32 = 0.01;
/// Most grid entries, segment pairs, planar steps along the cuts and point-in-face tests joining
/// may take: it bounds the time joining takes, far above what real sheets need.
const MAX_WORK: usize = 20_000_000;
/// Largest area of a region, as a fraction of each piece drawn as lines around it, for it to be a
/// hole in those pieces rather than a piece of its own.
const HOLE_FRACTION: f32 = 0.5;
/// Most vertices, crossings included.
const MAX_VERTICES: usize = 300_000;
/// Most grid cells a face is listed in; larger faces are kept apart and tested for every point.
const MAX_FACE_CELLS: usize = 64;

/// A straight cut between two points, in SVG pixels.
pub type Segment = [Point; 2];
type Vertex = usize;
type Face = usize;
/// A connected part of the cut graph.
type Component = usize;
/// An undirected edge, as its two vertices, smaller first.
type Edge = [Vertex; 2];
/// Cell of a grid, as integer coordinates.
type Cell = [i64; 2];

/// Why joining the cuts was given up.
#[derive(Debug)]
pub enum TooComplex {
    /// It would take too long.
    Work,
    /// The cuts cross in too many places.
    Vertices { max_vertices: usize },
}

impl std::fmt::Display for TooComplex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Work => write!(f, "the cuts are too complex to join"),
            Self::Vertices { max_vertices } => {
                write!(f, "the cuts cross into more than {max_vertices} vertices")
            }
        }
    }
}

/// Cut lines as a graph of straight segments.
#[derive(Default)]
pub struct Cuts {
    points: Vec<Point>,
    /// The vertices, on a grid whose cells are the join tolerance wide.
    vertex_grid: HashMap<Cell, Vec<Vertex>>,
    /// Segments; may hold duplicates until joined.
    segments: Vec<Edge>,
    /// The cuts as drawn.
    drawn: Vec<Drawn>,
}

/// One cut as drawn: its vertices in order.
struct Drawn {
    path: Vec<Vertex>,
    closure: Closure,
}

/// What the cuts do to the sheet.
pub struct Joined {
    /// Loops whose non-zero winding interior is the material: each goes once around a region,
    /// one way to add it and the other way to take it away.
    pub material: Vec<Polyline>,
    /// Cut edges with material on one side only, where walls stand.
    pub walls: Vec<Segment>,
    /// Cut lines through the material: slits, and edges between neighbouring pieces.
    pub slits: Vec<Segment>,
    /// Every cut edge, slits included.
    pub edges: Vec<Segment>,
}

impl Cuts {
    /// Adds a cut along `points`, back to the first one if `closure` is closed.
    pub fn add(&mut self, points: &[Point], closure: Closure) {
        let mut path: Vec<Vertex> = points.iter().map(|point| self.snap(*point)).collect();
        path.dedup();
        if closure == Closure::Closed && path.len() > 1 && path.first() == path.last() {
            path.pop();
        }
        let closing = match closure {
            Closure::Closed if path.len() > 1 => path.last().zip(path.first()),
            _ => None,
        };
        let pairs = path.windows(2).map(|pair| (&pair[0], &pair[1]));
        self.segments
            .extend(pairs.chain(closing).map(|(&a, &b)| edge_key(a, b)));
        self.drawn.push(Drawn { path, closure });
    }

    /// The vertex nearest `point` within the join tolerance, or else a new vertex there.
    fn snap(&mut self, point: Point) -> Vertex {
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
        self.segments.sort_unstable();
        self.segments.dedup();
        let cells =
            (2.0 * (self.segments.len() as f32).sqrt()).clamp(MIN_SEGMENT_CELLS, MAX_SEGMENT_CELLS);
        let grid = Grid::fitted(&self.points, cells);
        let index = self.index_segments(&grid, &mut work)?;
        let mut splits: Vec<Vec<Vertex>> = vec![Vec::new(); self.segments.len()];
        self.split_at_crossings(&index, &grid, &mut splits, &mut work)?;
        self.split_at_vertices(&index, &grid, &mut splits, &mut work)?;
        let pieces = self.pieces(splits);

        let mut planar: Vec<Edge> = pieces
            .values()
            .flat_map(|chain| chain.windows(2).map(|pair| edge_key(pair[0], pair[1])))
            .collect();
        planar.sort_unstable();
        planar.dedup();
        let mut graph = Graph::new(&self.points, &planar);
        let pruned = graph.prune_branches();
        let faces = graph.faces();
        let outer = faces.outer_faces();
        let flips = self.flipping_edges(&pieces, &graph, &faces, &outer, &mut work)?;
        let face_grid = Grid::fitted(&self.points, FACE_CELLS);
        let is_material = faces.classify(&graph, &outer, &flips, face_grid, &mut work)?;
        let edges = graph.edges(&faces, &is_material);
        let mut slits = edges.slits;
        slits.extend(&pruned);
        let mut all = edges.all;
        all.extend(pruned);
        Ok(Joined {
            material: faces.material(&outer, &is_material),
            walls: edges.walls,
            slits,
            edges: all,
        })
    }

    /// The segments in the grid cells they pass through.
    fn index_segments(
        &self,
        grid: &Grid,
        work: &mut Work,
    ) -> Result<HashMap<Cell, Vec<usize>>, TooComplex> {
        let mut index: HashMap<Cell, Vec<usize>> = HashMap::new();
        for (segment, ends) in self.segments.iter().enumerate() {
            let [start, end] = ends.map(|vertex| self.points[vertex]);
            work.add(cell_count_along(start, end, grid))?;
            for cell in cells_along(start, end, grid) {
                index.entry(cell).or_default().push(segment);
            }
        }
        Ok(index)
    }

    /// Records a vertex where each two segments cross.
    fn split_at_crossings(
        &mut self,
        index: &HashMap<Cell, Vec<usize>>,
        grid: &Grid,
        splits: &mut [Vec<Vertex>],
        work: &mut Work,
    ) -> Result<(), TooComplex> {
        let mut cells: Vec<Cell> = index.keys().copied().collect();
        cells.sort_unstable();
        for cell in cells {
            let list = &index[&cell];
            work.add(list.len() * list.len().saturating_sub(1) / 2)?;
            for (i, &first) in list.iter().enumerate() {
                for &second in &list[i + 1..] {
                    self.split_at_crossing(first, second, cell, grid, splits);
                }
                if self.points.len() > MAX_VERTICES {
                    return Err(TooComplex::Vertices {
                        max_vertices: MAX_VERTICES,
                    });
                }
            }
        }
        Ok(())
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
        let Some(point) = intersection(a, b, c, d) else {
            return;
        };
        if !grid.is_near(cell, point) {
            return;
        }
        let vertex = self.snap(point);
        for segment in [first, second] {
            if !self.segments[segment].contains(&vertex) {
                splits[segment].push(vertex);
            }
        }
    }

    /// Records each vertex, crossings included, on the segments it lies on.
    fn split_at_vertices(
        &self,
        index: &HashMap<Cell, Vec<usize>>,
        grid: &Grid,
        splits: &mut [Vec<Vertex>],
        work: &mut Work,
    ) -> Result<(), TooComplex> {
        for (vertex, &point) in self.points.iter().enumerate() {
            for cell in grid.cells_near(point) {
                let Some(list) = index.get(&cell) else {
                    continue;
                };
                work.add(list.len())?;
                for &segment in list {
                    if self.lies_inside(vertex, self.segments[segment]) {
                        splits[segment].push(vertex);
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `vertex` lies on `segment` within the join tolerance, away from its ends.
    fn lies_inside(&self, vertex: Vertex, segment: Edge) -> bool {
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

    /// The vertices along each segment from its first vertex to its second, splits included.
    fn pieces(&self, mut splits: Vec<Vec<Vertex>>) -> Pieces {
        let mut pieces = HashMap::with_capacity(self.segments.len());
        for (segment, &[a, b]) in self.segments.iter().enumerate() {
            let mut inner = std::mem::take(&mut splits[segment]);
            let (start, end) = (self.points[a], self.points[b]);
            let along = |vertex: &Vertex| projection(self.points[*vertex], start, end);
            inner.sort_by(|x, y| along(x).total_cmp(&along(y)));
            let mut chain = vec![a];
            chain.extend(inner);
            chain.push(b);
            chain.dedup();
            pieces.insert([a, b], chain);
        }
        pieces
    }

    /// The planar edges across which the material changes: those on an odd number of loops,
    /// the distinct closed cuts and the boundary of the region open cuts outline in each part.
    fn flipping_edges(
        &self,
        pieces: &Pieces,
        graph: &Graph,
        faces: &Faces,
        outer: &[Face],
        work: &mut Work,
    ) -> Result<HashSet<Edge>, TooComplex> {
        let drawn = self.drawn_edges(pieces, work)?;
        let outlining = drawn.outlining_edges();
        let mut outlined: HashMap<Component, Face> = HashMap::new();
        for &face in outer {
            let vertices = &faces.list[face].vertices;
            let next = vertices.iter().cycle().skip(1);
            let has_open_boundary = vertices
                .iter()
                .zip(next)
                .any(|(a, b)| outlining.contains(&edge_key(*a, *b)));
            if has_open_boundary {
                outlined.insert(faces.list[face].component, face);
            }
        }
        let adjacency = faces.adjacency(graph, &outlined);
        let mut regions: Vec<Vec<Edge>> = adjacency
            .iter()
            .map(|(component, adjacency)| {
                open_region(
                    outlined[component],
                    adjacency,
                    &outlining,
                    &drawn,
                    &faces.list,
                )
            })
            .filter(|region| !region.is_empty())
            .collect();
        regions.sort_unstable();
        regions.dedup();

        let mut count: HashMap<Edge, usize> = HashMap::new();
        let distinct_regions = regions
            .iter()
            .filter(|region| drawn.closed.binary_search(region).is_err());
        for edge in drawn.closed.iter().chain(distinct_regions).flatten() {
            *count.entry(*edge).or_default() += 1;
        }
        Ok(count
            .into_iter()
            .filter(|(_, count)| count % 2 == 1)
            .map(|(edge, _)| edge)
            .collect())
    }

    /// The planar edges of the distinct closed cuts, sorted, and of the open cuts.
    fn drawn_edges(&self, pieces: &Pieces, work: &mut Work) -> Result<DrawnEdges, TooComplex> {
        let walks = self.walks();
        let mut drawn = DrawnEdges {
            closed: Vec::with_capacity(walks.closed.len()),
            closed_edges: HashSet::new(),
            open: HashSet::new(),
        };
        let mut planar = |walk: &[Vertex]| -> Result<Vec<[Vertex; 2]>, TooComplex> {
            let steps: Vec<[Vertex; 2]> = walk
                .windows(2)
                .filter(|pair| pair[0] != pair[1])
                .flat_map(|pair| planar_steps(pieces, pair[0], pair[1]))
                .collect();
            work.add(steps.len())?;
            Ok(steps)
        };
        for walk in &walks.closed {
            let edges = loop_edges(planar(walk)?);
            if !edges.is_empty() {
                drawn.closed.push(edges);
            }
        }
        for walk in &walks.open {
            drawn
                .open
                .extend(planar(walk)?.into_iter().map(|[a, b]| edge_key(a, b)));
        }
        drawn.closed.sort_unstable();
        drawn.closed.dedup();
        drawn.closed_edges = drawn.closed.iter().flatten().copied().collect();
        Ok(drawn)
    }
}

/// The planar edges the cuts go along.
struct DrawnEdges {
    /// The edges of each distinct closed cut, sorted, the cuts sorted too.
    closed: Vec<Vec<Edge>>,
    /// The edges of all the closed cuts.
    closed_edges: HashSet<Edge>,
    open: HashSet<Edge>,
}

impl DrawnEdges {
    /// The edges open cuts go along, less those of closed cuts that open cuts go all the way
    /// round: those open cuts are copies of the closed ones.
    fn outlining_edges(&self) -> HashSet<Edge> {
        let mut outlining = self.open.clone();
        for edges in &self.closed {
            if edges.iter().all(|edge| self.open.contains(edge)) {
                for edge in edges {
                    outlining.remove(edge);
                }
            }
        }
        outlining
    }
}

/// The edges of a connected part with the faces on their two sides.
struct Adjacency {
    /// The faces next to each face, with the edge between them.
    across: HashMap<Face, Vec<Across>>,
    /// Every edge of the part with its two faces.
    edges: Vec<EdgeSides>,
}

#[derive(Clone, Copy)]
struct Across {
    face: Face,
    edge: Edge,
}

#[derive(Clone, Copy)]
struct EdgeSides {
    edge: Edge,
    sides: [Face; 2],
}

/// The region of a connected part that open cuts outline: the faces reached from its outer face
/// `outer_face` across `outlining` edges, such as a neighbour or a tab drawn as lines. Closed
/// cuts stop it, except from outside where open cuts also go along them, as where a closed notch
/// meets an outline written as lines. Returned as the edges of its loops, sorted.
fn open_region(
    outer_face: Face,
    adjacency: &Adjacency,
    outlining: &HashSet<Edge>,
    drawn: &DrawnEdges,
    faces: &[FaceLoop],
) -> Vec<Edge> {
    let area = |face: &Face| faces[*face].area.abs();
    let is_hole_among = |inside: f32, around: &[Face]| {
        !around.is_empty()
            && around
                .iter()
                .all(|face| inside < HOLE_FRACTION * area(face))
    };
    let depth = flood(outer_face, adjacency, outlining, drawn);
    // A small face reached only through pieces is a hole in them drawn as lines, such as one
    // with a slit at a corner or half-arcs left by overlap removal: jigsaw pieces are alike.
    let holes: HashSet<Face> = depth
        .iter()
        .filter(|(_, steps)| **steps >= 2)
        .filter(|(face, steps)| {
            let shallower: Vec<Face> = neighbours_of(face, adjacency)
                .filter(|other| depth_below(&depth, other, **steps))
                .collect();
            is_hole_among(area(face), &shallower)
        })
        .map(|(face, _)| *face)
        .collect();
    let mut reached: HashSet<Face> = depth
        .keys()
        .copied()
        .filter(|face| !holes.contains(face))
        .collect();
    for enclosed in enclosed_groups(outer_face, adjacency, &reached, &holes, drawn) {
        let neighbours: HashSet<Face> = enclosed
            .iter()
            .flat_map(|face| neighbours_of(face, adjacency))
            .filter(|face| !enclosed.contains(face))
            .collect();
        let bordering: Vec<Face> = neighbours
            .iter()
            .copied()
            .filter(|face| reached.contains(face))
            .collect();
        let is_within_one_piece = bordering.len() == 1 && neighbours.len() == 1;
        let group_area: f32 = enclosed.iter().map(area).sum();
        // A hole within one piece, or one much smaller than every piece around it (a finger
        // notch on the line between two pieces), is inside the region; a closed part among
        // pieces of its size drawn as lines is not.
        if is_within_one_piece || is_hole_among(group_area, &bordering) {
            reached.extend(enclosed);
        }
    }
    let in_region = |face: Face| face != outer_face && reached.contains(&face);
    let mut region: Vec<Edge> = adjacency
        .edges
        .iter()
        .filter(|sides| in_region(sides.sides[0]) != in_region(sides.sides[1]))
        .map(|sides| sides.edge)
        .collect();
    region.sort_unstable();
    region
}

/// The faces reached from `outer_face` across `outlining` edges, with the number of edges
/// crossed to reach each. Closed cuts stop it, except from outside where open cuts also go along
/// them.
fn flood(
    outer_face: Face,
    adjacency: &Adjacency,
    outlining: &HashSet<Edge>,
    drawn: &DrawnEdges,
) -> HashMap<Face, usize> {
    let mut depth: HashMap<Face, usize> = HashMap::from([(outer_face, 0)]);
    let mut queue = VecDeque::from([outer_face]);
    while let Some(face) = queue.pop_front() {
        let next = depth[&face] + 1;
        for across in adjacency.across.get(&face).into_iter().flatten() {
            let is_crossable = outlining.contains(&across.edge)
                && (face == outer_face || !drawn.closed_edges.contains(&across.edge));
            if is_crossable && !depth.contains_key(&across.face) {
                depth.insert(across.face, next);
                queue.push_back(across.face);
            }
        }
    }
    depth
}

/// Whether `face` was reached in fewer steps than `limit`, and is not the outer face.
fn depth_below(depth: &HashMap<Face, usize>, face: &Face, limit: usize) -> bool {
    depth
        .get(face)
        .is_some_and(|depth| *depth > 0 && *depth < limit)
}

fn neighbours_of<'a>(face: &Face, adjacency: &'a Adjacency) -> impl Iterator<Item = Face> + 'a {
    adjacency
        .across
        .get(face)
        .into_iter()
        .flatten()
        .map(|across| across.face)
}

/// Faces of a connected part that belong together.
type FaceGroup = Vec<Face>;

/// The groups of faces outside `reached` that do not touch the outer face, those `reached`
/// encloses, split where closed cuts go: each is what one closed cut holds.
fn enclosed_groups(
    outer_face: Face,
    adjacency: &Adjacency,
    reached: &HashSet<Face>,
    holes: &HashSet<Face>,
    drawn: &DrawnEdges,
) -> Vec<FaceGroup> {
    let mut grouped: HashSet<Face> = HashSet::new();
    let mut groups = Vec::new();
    let mut faces: Vec<Face> = adjacency.across.keys().copied().collect();
    faces.sort_unstable();
    for start in faces {
        if reached.contains(&start) || holes.contains(&start) || !grouped.insert(start) {
            continue;
        }
        let mut group = vec![start];
        let mut touches_outside = false;
        let mut index = 0;
        while let Some(&face) = group.get(index) {
            index += 1;
            for across in adjacency.across.get(&face).into_iter().flatten() {
                if across.face == outer_face {
                    touches_outside = true;
                } else if !reached.contains(&across.face)
                    && !holes.contains(&across.face)
                    && !drawn.closed_edges.contains(&across.edge)
                    && grouped.insert(across.face)
                {
                    group.push(across.face);
                }
            }
        }
        if !touches_outside {
            groups.push(group);
        }
    }
    groups
}

impl Cuts {
    /// The cuts as walks along their vertices. Open cuts that meet end to end, where no other
    /// open cut ends, are chained, and a chain that comes back to its start is a closed walk: a
    /// hole written as separate lines is closed even where a slit or divider touches it.
    fn walks(&self) -> Walks {
        let mut walks = Walks {
            closed: Vec::new(),
            open: Vec::new(),
        };
        let mut open: Vec<&Vec<Vertex>> = Vec::new();
        for drawn in &self.drawn {
            let first = drawn.path.first().copied();
            match drawn.closure {
                Closure::Closed => walks
                    .closed
                    .push(drawn.path.iter().copied().chain(first).collect()),
                Closure::Open if drawn.path.len() < 2 => {}
                Closure::Open => open.push(&drawn.path),
            }
        }
        let mut ends: HashMap<Vertex, Vec<PathEnd>> = HashMap::new();
        for (path, vertices) in open.iter().enumerate() {
            let sides = [
                (vertices[0], Side::Start),
                (vertices[vertices.len() - 1], Side::Finish),
            ];
            for (vertex, side) in sides {
                ends.entry(vertex).or_default().push(PathEnd { path, side });
            }
        }
        let mut is_chained = vec![false; open.len()];
        for start in 0..open.len() {
            if is_chained[start] {
                continue;
            }
            is_chained[start] = true;
            let mut chain = open[start].clone();
            let mut members = vec![start];
            let mut arrived = PathEnd {
                path: start,
                side: Side::Finish,
            };
            let mut is_closed = false;
            while let Some(next) = continuation(&ends, chain[chain.len() - 1], arrived) {
                if next.path == start {
                    is_closed = next.side == Side::Start;
                    break;
                }
                if is_chained[next.path] {
                    break;
                }
                is_chained[next.path] = true;
                members.push(next.path);
                let mut vertices = open[next.path].clone();
                if next.side == Side::Finish {
                    vertices.reverse();
                }
                chain.extend(vertices.into_iter().skip(1));
                arrived = PathEnd {
                    path: next.path,
                    side: next.side.other(),
                };
            }
            if is_closed {
                walks.closed.push(chain);
                continue;
            }
            // A chain that does not close is kept as its separate cuts.
            walks
                .open
                .extend(members.iter().map(|&path| open[path].clone()));
        }
        for walk in &mut walks.closed {
            *walk = canonical_loop(walk);
        }
        for walk in &mut walks.open {
            if walk.last() < walk.first() {
                walk.reverse();
            }
        }
        // Copies of the same cut are walked once.
        for list in [&mut walks.closed, &mut walks.open] {
            list.sort_unstable();
            list.dedup();
        }
        walks
    }
}

/// The closed walk `walk`, ending where it starts, from its smallest vertex and in the direction
/// that compares smaller, so that copies drawn from another start or the other way compare equal.
fn canonical_loop(walk: &[Vertex]) -> Vec<Vertex> {
    let Some((_, cycle)) = walk.split_last() else {
        return Vec::new();
    };
    let Some(start) = (0..cycle.len()).min_by_key(|&index| cycle[index]) else {
        return walk.to_vec();
    };
    let count = cycle.len();
    let forward: Vec<Vertex> = (0..=count)
        .map(|step| cycle[(start + step) % count])
        .collect();
    let backward: Vec<Vertex> = (0..=count)
        .map(|step| cycle[(start + count - step % count) % count])
        .collect();
    forward.min(backward)
}

/// The cuts as walks along vertices, a closed walk ending where it starts.
struct Walks {
    closed: Vec<Vec<Vertex>>,
    open: Vec<Vec<Vertex>>,
}

/// Which end of a drawn open cut.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Start,
    Finish,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Start => Self::Finish,
            Self::Finish => Self::Start,
        }
    }
}

/// An end of one of the open cuts.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PathEnd {
    path: usize,
    side: Side,
}

/// The other open cut end at `vertex` when exactly two ends meet there, one of them `arrived`.
fn continuation(
    ends: &HashMap<Vertex, Vec<PathEnd>>,
    vertex: Vertex,
    arrived: PathEnd,
) -> Option<PathEnd> {
    match ends.get(&vertex)?.as_slice() {
        [a, b] if *a == arrived => Some(*b),
        [a, b] if *b == arrived => Some(*a),
        _ => None,
    }
}

struct Near {
    vertex: Vertex,
    distance: f32,
}

/// The vertices along each segment, by the segment's two vertices.
type Pieces = HashMap<Edge, Vec<Vertex>>;

/// The planar edges, as directed steps, along the drawn segment from `from` to `to`.
fn planar_steps(pieces: &Pieces, from: Vertex, to: Vertex) -> Vec<[Vertex; 2]> {
    let chain = &pieces[&edge_key(from, to)];
    let steps = chain.windows(2).map(|pair| [pair[0], pair[1]]);
    if from < to {
        steps.collect()
    } else {
        steps.rev().map(|[a, b]| [b, a]).collect()
    }
}

/// The edges a closed walk goes along an odd number of times on balance, once the walk is divided
/// by the number of times it goes round, sorted. They form loops: a walk that goes back over an
/// edge leaves it out, one that goes round twice counts once, and one that crosses its own
/// interior twice the same way leaves that crossing out.
fn loop_edges(steps: impl IntoIterator<Item = [Vertex; 2]>) -> Vec<Edge> {
    let mut net: HashMap<Edge, i64> = HashMap::new();
    for [a, b] in steps {
        *net.entry(edge_key(a, b)).or_default() += if a < b { 1 } else { -1 };
    }
    let rounds = net
        .values()
        .fold(0, |rounds, net| gcd(rounds, net.unsigned_abs()));
    let mut edges: Vec<Edge> = net
        .into_iter()
        .filter(|(_, net)| (net.unsigned_abs() / rounds.max(1)) % 2 == 1)
        .map(|(edge, _)| edge)
        .collect();
    edges.sort_unstable();
    edges
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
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
            return Err(TooComplex::Work);
        }
        Ok(())
    }
}

fn edge_key(a: Vertex, b: Vertex) -> Edge {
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

/// A grid of square cells.
struct Grid {
    origin: Point,
    cell_px: f32,
}

impl Grid {
    /// A grid with about `cells` cells along the larger side of the bulk of `points`, and at most
    /// `MAX_GRID_CELLS` along the larger side of them all.
    fn fitted(points: &[Point], cells: f32) -> Self {
        let full_extent =
            Rect::from_points(points).map_or(0.0, |bounds| bounds.width().max(bounds.height()));
        let quantiles = |coordinate: fn(&Point) -> f32| {
            let mut values: Vec<f32> = points.iter().map(coordinate).collect();
            values.sort_by(f32::total_cmp);
            let skip = (values.len() as f32 * GRID_OUTLIER_FRACTION) as usize;
            let low = values.get(skip).copied().unwrap_or(0.0);
            let high = values
                .len()
                .checked_sub(skip + 1)
                .and_then(|index| values.get(index))
                .copied()
                .unwrap_or(0.0);
            [low, high]
        };
        let [left, right] = quantiles(|point| point.x);
        let [top, bottom] = quantiles(|point| point.y);
        Self {
            origin: Point::from_xy(left, top),
            cell_px: ((right - left).max(bottom - top) / cells)
                .max(full_extent / MAX_GRID_CELLS)
                .max(JOIN_TOLERANCE_PX),
        }
    }

    fn cell(&self, point: Point) -> Cell {
        grid_cell(point, self.origin, self.cell_px)
    }

    /// The cells within the join tolerance of `point`: one, or up to four near a corner.
    fn cells_near(&self, point: Point) -> impl Iterator<Item = Cell> + use<> {
        let offset = Point::from_xy(JOIN_TOLERANCE_PX, JOIN_TOLERANCE_PX);
        let [left, top] = self.cell(point - offset);
        let [right, bottom] = self.cell(point + offset);
        (left..=right).flat_map(move |x| (top..=bottom).map(move |y| [x, y]))
    }

    /// Whether `point` lies in `cell` or within the join tolerance of it.
    fn is_near(&self, [x, y]: Cell, point: Point) -> bool {
        let left = self.origin.x + x as f32 * self.cell_px - JOIN_TOLERANCE_PX;
        let top = self.origin.y + y as f32 * self.cell_px - JOIN_TOLERANCE_PX;
        let size = self.cell_px + 2.0 * JOIN_TOLERANCE_PX;
        (left..left + size).contains(&point.x) && (top..top + size).contains(&point.y)
    }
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

/// The number of cells the segment from `start` to `end` passes through.
fn cell_count_along(start: Point, end: Point, grid: &Grid) -> usize {
    let [x, y] = grid.cell(start);
    let [end_x, end_y] = grid.cell(end);
    ((end_x - x).unsigned_abs() + (end_y - y).unsigned_abs() + 1) as usize
}

/// The cells the segment from `start` to `end` passes through.
fn cells_along(start: Point, end: Point, grid: &Grid) -> impl Iterator<Item = Cell> {
    let [mut x, mut y] = grid.cell(start);
    let mut along_x = Axis::new(end.x - start.x, start.x, x, grid.origin.x, grid.cell_px);
    let mut along_y = Axis::new(end.y - start.y, start.y, y, grid.origin.y, grid.cell_px);
    let steps = cell_count_along(start, end, grid) - 1;
    std::iter::once([x, y]).chain((0..steps).map(move |_| {
        if along_x.next < along_y.next {
            x += along_x.step;
            along_x.next += along_x.increment;
        } else {
            y += along_y.step;
            along_y.next += along_y.increment;
        }
        [x, y]
    }))
}

/// Where the projection of `point` falls on the line from `start` (0) to `end` (1).
fn projection(point: Point, start: Point, end: Point) -> f32 {
    let direction = end - start;
    let length_squared = direction.x * direction.x + direction.y * direction.y;
    ((point.x - start.x) * direction.x + (point.y - start.y) * direction.y) / length_squared
}

/// The point where the segments `a`–`b` and `c`–`d` cross, away from their ends.
fn intersection(a: Point, b: Point, c: Point, d: Point) -> Option<Point> {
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
    fn new(points: &'a [Point], edges: &[Edge]) -> Self {
        let mut neighbours = vec![Vec::new(); points.len()];
        for &[a, b] in edges {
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
        let mut removed: HashSet<Edge> = HashSet::new();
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
        let mut of_edge: Vec<Vec<Option<Face>>> = self
            .neighbours
            .iter()
            .map(|list| vec![None; list.len()])
            .collect();
        let mut list: Vec<FaceLoop> = Vec::new();
        for start in 0..self.points.len() {
            for first in 0..self.neighbours[start].len() {
                if of_edge[start][first].is_some() {
                    continue;
                }
                let face = list.len();
                let mut vertices = Vec::new();
                let mut from = start;
                let mut index = first;
                while of_edge[from][index].is_none() {
                    of_edge[from][index] = Some(face);
                    vertices.push(from);
                    let to = self.neighbours[from][index];
                    let arrival = position[&[to, from]];
                    let count = self.neighbours[to].len();
                    index = (arrival + count - 1) % count;
                    from = to;
                }
                let points: Polyline = vertices.iter().map(|&v| self.points[v]).collect();
                list.push(FaceLoop {
                    area: signed_area(&points),
                    bounds: Rect::from_points(&points),
                    component: component[start],
                    points,
                    vertices,
                });
            }
        }
        let of_edge = of_edge
            .into_iter()
            .map(|faces| {
                faces
                    .into_iter()
                    .map(|face| face.expect("every directed edge is on a face"))
                    .collect()
            })
            .collect();
        Faces {
            list,
            of_edge,
            position,
            vertex_component: component,
        }
    }

    /// The connected part of the graph each vertex belongs to, numbered from zero.
    fn components(&self) -> Vec<Component> {
        let mut component: Vec<Option<usize>> = vec![None; self.points.len()];
        let mut count = 0;
        for start in 0..self.points.len() {
            if component[start].is_some() {
                continue;
            }
            let mut stack = vec![start];
            component[start] = Some(count);
            while let Some(vertex) = stack.pop() {
                for &other in &self.neighbours[vertex] {
                    if component[other].is_none() {
                        component[other] = Some(count);
                        stack.push(other);
                    }
                }
            }
            count += 1;
        }
        component
            .into_iter()
            .map(|component| component.expect("every vertex is visited"))
            .collect()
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

/// A step from a face to a neighbouring one, across an edge.
#[derive(Clone, Copy)]
struct FaceStep {
    face: Face,
    /// Whether material changes across the edge.
    flips: bool,
}

/// The boundary walk of one face.
struct FaceLoop {
    vertices: Vec<Vertex>,
    points: Polyline,
    /// Signed area in square SVG pixels.
    area: f32,
    bounds: Option<Rect>,
    component: Component,
}

/// The faces of the graph.
struct Faces {
    list: Vec<FaceLoop>,
    /// The face on the side of each directed edge, indexed like the neighbour lists.
    of_edge: Vec<Vec<Face>>,
    /// Index of each neighbour in the neighbour list of a vertex, by `[vertex, neighbour]`.
    position: HashMap<[Vertex; 2], usize>,
    /// The connected part of the graph each vertex belongs to.
    vertex_component: Vec<Component>,
}

impl Faces {
    /// The faces on the two sides of the edge from `vertex` to `other`.
    fn sides(&self, vertex: Vertex, other: Vertex) -> [Face; 2] {
        [
            self.of_edge[vertex][self.position[&[vertex, other]]],
            self.of_edge[other][self.position[&[other, vertex]]],
        ]
    }

    /// The outer face of each connected part with edges: the one enclosing the largest area.
    fn outer_faces(&self) -> Vec<Face> {
        let mut outer: HashMap<Component, Face> = HashMap::new();
        for (face, face_loop) in self.list.iter().enumerate() {
            let largest = outer.entry(face_loop.component).or_insert(face);
            if face_loop.area.abs() > self.list[*largest].area.abs() {
                *largest = face;
            }
        }
        let mut outer: Vec<Face> = outer.into_values().collect();
        outer.sort_unstable();
        outer
    }

    /// The edges of each of the `wanted` connected parts with the faces on their two sides; an
    /// edge with the same face on both sides is left out.
    fn adjacency<T>(
        &self,
        graph: &Graph,
        wanted: &HashMap<Component, T>,
    ) -> HashMap<Component, Adjacency> {
        let mut by_component: HashMap<Component, Adjacency> = HashMap::new();
        for (vertex, list) in graph.neighbours.iter().enumerate() {
            if !wanted.contains_key(&self.vertex_component[vertex]) {
                continue;
            }
            for &other in list {
                if other < vertex {
                    continue;
                }
                let sides = self.sides(vertex, other);
                if sides[0] == sides[1] {
                    continue;
                }
                let edge = edge_key(vertex, other);
                let adjacency = by_component
                    .entry(self.vertex_component[vertex])
                    .or_insert_with(|| Adjacency {
                        across: HashMap::new(),
                        edges: Vec::new(),
                    });
                adjacency.edges.push(EdgeSides { edge, sides });
                for [from, to] in [sides, [sides[1], sides[0]]] {
                    adjacency
                        .across
                        .entry(from)
                        .or_default()
                        .push(Across { face: to, edge });
                }
            }
        }
        by_component
    }

    /// Whether each face is material, from the flipping edges between it and the outside.
    fn classify(
        &self,
        graph: &Graph,
        outer: &[Face],
        flips: &HashSet<Edge>,
        grid: Grid,
        work: &mut Work,
    ) -> Result<Vec<bool>, TooComplex> {
        let relative = self.parity_in_components(graph, outer, flips);
        let mut order = outer.to_vec();
        order.sort_by(|a, b| {
            let area = |face: &Face| self.list[*face].area.abs();
            area(b).total_cmp(&area(a))
        });
        let mut members: HashMap<Component, Vec<Face>> = HashMap::new();
        for (face, face_loop) in self.list.iter().enumerate() {
            members.entry(face_loop.component).or_default().push(face);
        }

        let mut is_material = vec![false; self.list.len()];
        let mut placed = FaceGrid::new(grid);
        for outer_face in order {
            // Connected parts share no vertex, so this point is strictly inside or outside the
            // faces of the others.
            let sample = self.list[outer_face].points[0];
            let parent = placed.innermost(sample, &self.list, work)?;
            let around = parent.is_some_and(|face| is_material[face]);
            for &face in &members[&self.list[outer_face].component] {
                is_material[face] = around != relative[face];
                if face != outer_face {
                    placed.insert(face, &self.list[face], work)?;
                }
            }
        }
        Ok(is_material)
    }

    /// Whether each face differs in material from the outer face of its connected part: whether
    /// an odd number of flipping edges lies on the shortest way between them.
    fn parity_in_components(
        &self,
        graph: &Graph,
        outer: &[Face],
        flips: &HashSet<Edge>,
    ) -> Vec<bool> {
        let mut steps: Vec<Vec<FaceStep>> = vec![Vec::new(); self.list.len()];
        for (vertex, list) in graph.neighbours.iter().enumerate() {
            for &other in list {
                let [left, right] = self.sides(vertex, other);
                if left != right {
                    steps[left].push(FaceStep {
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
            for step in &steps[face] {
                if parity[step.face].is_none() {
                    parity[step.face] = Some(here != step.flips);
                    queue.push_back(step.face);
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
    fn material(&self, outer: &[Face], is_material: &[bool]) -> Vec<Polyline> {
        let outer_of: HashMap<Component, Face> = outer
            .iter()
            .map(|&face| (self.list[face].component, face))
            .collect();
        let mut material = Vec::new();
        for (face, face_loop) in self.list.iter().enumerate() {
            let outer_face = outer_of[&face_loop.component];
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

/// The bounded faces placed so far, on a grid, with their edges by grid row so that a point is
/// tested against the edges of its row only.
struct FaceGrid {
    grid: Grid,
    /// Faces spanning a few cells, in each cell they cover.
    cells: HashMap<Cell, Vec<Face>>,
    /// Faces spanning more cells.
    large: Vec<Face>,
    /// The edges of each placed face, as the index of their first point, by grid row.
    rows: HashMap<Face, HashMap<i64, Vec<usize>>>,
}

impl FaceGrid {
    fn new(grid: Grid) -> Self {
        Self {
            grid,
            cells: HashMap::new(),
            large: Vec::new(),
            rows: HashMap::new(),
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
        let covered = ((right - left + 1) * (bottom - top + 1)) as usize;
        if covered > MAX_FACE_CELLS {
            self.large.push(face);
        } else {
            work.add(covered)?;
            for x in left..=right {
                for y in top..=bottom {
                    self.cells.entry([x, y]).or_default().push(face);
                }
            }
        }
        let points = &face_loop.points;
        let mut rows: HashMap<i64, Vec<usize>> = HashMap::new();
        for (index, a) in points.iter().enumerate() {
            let b = points[(index + 1) % points.len()];
            let [_, first] = self.grid.cell(Point::from_xy(a.x, a.y.min(b.y)));
            let [_, last] = self.grid.cell(Point::from_xy(a.x, a.y.max(b.y)));
            work.add((last - first + 1) as usize)?;
            for row in first..=last {
                rows.entry(row).or_default().push(index);
            }
        }
        self.rows.insert(face, rows);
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
        let local = self.cells.get(&cell).map(Vec::as_slice).unwrap_or_default();
        let mut candidates: Vec<Face> = local
            .iter()
            .chain(&self.large)
            .copied()
            .filter(|&face| {
                faces[face].bounds.is_some_and(|bounds| {
                    (bounds.left()..=bounds.right()).contains(&point.x)
                        && (bounds.top()..=bounds.bottom()).contains(&point.y)
                })
            })
            .collect();
        work.add(candidates.len())?;
        candidates.sort_by(|a, b| faces[*a].area.abs().total_cmp(&faces[*b].area.abs()));
        for face in candidates {
            let row = self.rows[&face]
                .get(&cell[1])
                .map(Vec::as_slice)
                .unwrap_or_default();
            work.add(row.len())?;
            if contains(&faces[face].points, row, point) {
                return Ok(Some(face));
            }
        }
        Ok(None)
    }
}

/// Whether the closed polyline encloses `point`, by the even-odd rule, given the edges (as the
/// index of their first point) that may cross the horizontal line through it.
fn contains(points: &[Point], edges: &[usize], point: Point) -> bool {
    let mut inside = false;
    for &index in edges {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        if (a.y > point.y) != (b.y > point.y) {
            let x = a.x + (point.y - a.y) / (b.y - a.y) * (b.x - a.x);
            if point.x < x {
                inside = !inside;
            }
        }
    }
    inside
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

    fn total_area_mm2(joined: &Joined) -> f32 {
        joined
            .material
            .iter()
            .map(|l| signed_area(l))
            .sum::<f32>()
            .abs()
            / (PX_PER_MM * PX_PER_MM)
    }

    #[test]
    fn jigsaw_lines_divide_without_making_holes() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 40.0), Closure::Closed);
        for i in 1..4 {
            let at = 10.0 * i as f32;
            cuts.add(&[mm(at, 0.0), mm(at, 40.0)], Closure::Open);
            cuts.add(&[mm(0.0, at), mm(40.0, at)], Closure::Open);
        }
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 16);
        assert!((total_area_mm2(&joined) - 1600.0).abs() < 0.5);
    }

    #[test]
    fn a_grid_of_lines_is_all_pieces() {
        let mut cuts = Cuts::default();
        for i in 0..4 {
            let at = 10.0 * i as f32;
            cuts.add(&[mm(at, 0.0), mm(at, 30.0)], Closure::Open);
            cuts.add(&[mm(0.0, at), mm(30.0, at)], Closure::Open);
        }
        let joined = cuts.join().unwrap();
        assert_eq!(joined.material.len(), 9);
        assert!((total_area_mm2(&joined) - 900.0).abs() < 0.5);
    }

    #[test]
    fn holes_drawn_as_lines_are_holes() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 30.0));
        lines(&mut cuts, &square(10.0, 10.0, 10.0));
        assert!((total_area_mm2(&cuts.join().unwrap()) - 800.0).abs() < 0.5);
    }

    #[test]
    fn a_loop_drawn_twice_round_counts_once() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        let mut twice = square(10.0, 10.0, 10.0);
        twice.extend(square(10.0, 10.0, 10.0));
        cuts.add(&twice, Closure::Closed);
        assert!((total_area_mm2(&cuts.join().unwrap()) - 800.0).abs() < 0.5);
    }

    #[test]
    fn a_notch_on_an_outline_drawn_as_lines_is_a_notch() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 30.0));
        cuts.add(
            &[mm(10.0, 0.0), mm(20.0, 0.0), mm(20.0, 5.0), mm(10.0, 5.0)],
            Closure::Closed,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - 850.0).abs() < 0.5);
    }

    #[test]
    fn a_closed_part_beside_one_drawn_as_lines_stays() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(30.0, 0.0), mm(60.0, 0.0), mm(60.0, 30.0), mm(30.0, 30.0)],
            Closure::Open,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - 1800.0).abs() < 0.5);
    }

    #[test]
    fn a_tab_added_as_lines_stays_with_its_part() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(10.0, 0.0), mm(10.0, -5.0), mm(20.0, -5.0), mm(20.0, 0.0)],
            Closure::Open,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - 950.0).abs() < 0.5);
    }

    #[test]
    fn a_closed_tab_on_an_outline_drawn_as_lines_stays() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 30.0));
        cuts.add(
            &[mm(10.0, 0.0), mm(20.0, 0.0), mm(20.0, -5.0), mm(10.0, -5.0)],
            Closure::Closed,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - 950.0).abs() < 0.5);
    }

    #[test]
    fn a_path_through_its_own_middle_twice_is_one_region() {
        let mut cuts = Cuts::default();
        // Two cells in one stroke: round the left one, along the middle, round the right one,
        // along the middle again the same way.
        let theta = [
            mm(10.0, 0.0),
            mm(10.0, 10.0),
            mm(0.0, 10.0),
            mm(0.0, 0.0),
            mm(10.0, 0.0),
            mm(10.0, 10.0),
            mm(20.0, 10.0),
            mm(20.0, 0.0),
        ];
        cuts.add(&theta, Closure::Closed);
        assert!((total_area_mm2(&cuts.join().unwrap()) - 200.0).abs() < 0.5);
    }

    #[test]
    fn a_hole_drawn_as_lines_with_a_slit_to_the_edge_stays_a_hole() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        lines(&mut cuts, &square(10.0, 10.0, 10.0));
        cuts.add(&[mm(15.0, 20.0), mm(15.0, 30.0)], Closure::Open);
        assert!((total_area_mm2(&cuts.join().unwrap()) - 800.0).abs() < 0.5);
    }

    #[test]
    fn a_notch_stays_beside_a_tab_added_as_lines() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(10.0, 0.0), mm(20.0, 0.0), mm(20.0, 5.0), mm(10.0, 5.0)],
            Closure::Closed,
        );
        cuts.add(
            &[mm(0.0, 10.0), mm(-5.0, 10.0), mm(-5.0, 20.0), mm(0.0, 20.0)],
            Closure::Open,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - (900.0 - 50.0 + 50.0)).abs() < 0.5);
    }

    #[test]
    fn a_shape_over_an_edge_beside_lines_follows_the_even_odd_rule() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(10.0, -5.0), mm(20.0, -5.0), mm(20.0, 5.0), mm(10.0, 5.0)],
            Closure::Closed,
        );
        cuts.add(
            &[mm(30.0, 0.0), mm(60.0, 0.0), mm(60.0, 30.0), mm(30.0, 30.0)],
            Closure::Open,
        );
        // The square less the rectangle's lower half, its upper half, and the neighbour.
        assert!(
            (total_area_mm2(&cuts.join().unwrap()) - (900.0 - 50.0 + 50.0 + 900.0)).abs() < 0.5
        );
    }

    #[test]
    fn closed_parts_inside_a_group_with_a_tab_as_lines_stay() {
        let mut cuts = Cuts::default();
        for row in 0..3 {
            for column in 0..3 {
                cuts.add(
                    &square(20.0 * column as f32, 20.0 * row as f32, 20.0),
                    Closure::Closed,
                );
            }
        }
        cuts.add(
            &[mm(25.0, 0.0), mm(25.0, -5.0), mm(35.0, -5.0), mm(35.0, 0.0)],
            Closure::Open,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - (3600.0 + 50.0)).abs() < 0.5);
    }

    #[test]
    fn an_outline_also_drawn_as_lines_keeps_its_tab() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(0.0, 0.0), mm(30.0, 0.0), mm(30.0, 30.0)],
            Closure::Open,
        );
        cuts.add(
            &[mm(30.0, 30.0), mm(0.0, 30.0), mm(0.0, 0.0)],
            Closure::Open,
        );
        cuts.add(
            &[mm(10.0, 0.0), mm(10.0, -5.0), mm(20.0, -5.0), mm(20.0, 0.0)],
            Closure::Open,
        );
        assert!((total_area_mm2(&cuts.join().unwrap()) - 950.0).abs() < 0.5);
    }

    #[test]
    fn a_bore_with_a_slit_in_a_part_drawn_as_lines_stays_a_hole() {
        let mut cuts = Cuts::default();
        cuts.add(&square(0.0, 0.0, 30.0), Closure::Closed);
        cuts.add(
            &[mm(30.0, 0.0), mm(60.0, 0.0), mm(60.0, 30.0), mm(30.0, 30.0)],
            Closure::Open,
        );
        cuts.add(&square(40.0, 10.0, 10.0), Closure::Closed);
        cuts.add(&[mm(45.0, 20.0), mm(45.0, 30.0)], Closure::Open);
        assert!((total_area_mm2(&cuts.join().unwrap()) - 1700.0).abs() < 0.5);
    }

    #[test]
    fn a_notch_on_the_line_between_pieces_drawn_as_lines_is_a_hole() {
        let mut cuts = Cuts::default();
        lines(&mut cuts, &square(0.0, 0.0, 30.0));
        lines(&mut cuts, &square(30.0, 0.0, 30.0));
        cuts.add(&square(25.0, 10.0, 10.0), Closure::Closed);
        assert!((total_area_mm2(&cuts.join().unwrap()) - 1700.0).abs() < 0.5);
    }

    #[test]
    fn a_closed_part_among_pieces_drawn_as_lines_stays() {
        let mut cuts = Cuts::default();
        for row in 0..3 {
            for column in 0..3 {
                let cell = square(20.0 * column as f32, 20.0 * row as f32, 20.0);
                if (row, column) == (1, 1) {
                    cuts.add(&cell, Closure::Closed);
                } else {
                    lines(&mut cuts, &cell);
                }
            }
        }
        assert!((total_area_mm2(&cuts.join().unwrap()) - 3600.0).abs() < 0.5);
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
