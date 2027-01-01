use super::{
    geometry::{Geometry, Point, Ring},
    geometry_helpers::{closed, distance_to_segment, inside, ring_area},
};

impl Geometry {
    /// An axis-aligned rectangle, as the four corners of a closed ring.
    pub fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        let (x0, x1) = (x0.min(x1), x0.max(x1));
        let (y0, y1) = (y0.min(y1), y0.max(y1));
        Geometry::Polygon(vec![vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]])
    }

    /// `[x0, y0, x1, y1]`, or `None` for a geometry with no coordinates.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        self.for_each_point(&mut |p| {
            for axis in 0..2 {
                lo[axis] = lo[axis].min(p[axis]);
                hi[axis] = hi[axis].max(p[axis]);
            }
        });
        lo[0].is_finite().then_some([lo[0], lo[1], hi[0], hi[1]])
    }

    /// Every coordinate, whatever the shape.
    pub fn for_each_point(&self, visit: &mut impl FnMut(Point)) {
        match self {
            Geometry::Point(p) => visit(*p),
            Geometry::MultiPoint(points) | Geometry::LineString(points) => {
                points.iter().copied().for_each(&mut *visit)
            }
            Geometry::MultiLineString(lines) => {
                lines.iter().flatten().copied().for_each(&mut *visit)
            }
            Geometry::Polygon(rings) => rings.iter().flatten().copied().for_each(&mut *visit),
            Geometry::MultiPolygon(polygons) => polygons
                .iter()
                .flatten()
                .flatten()
                .copied()
                .for_each(&mut *visit),
        }
    }

    /// Every polygon in this geometry, as its rings. Empty for points and lines.
    pub fn polygons(&self) -> Vec<&Vec<Ring>> {
        match self {
            Geometry::Polygon(rings) => vec![rings],
            Geometry::MultiPolygon(polygons) => polygons.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Every open path to stroke: polygon rings and line strings alike.
    ///
    /// Rings come back closed — the last point repeats the first — because that
    /// is what draws a complete outline, and a `LineString` does not, because
    /// closing one would draw an edge nobody asked for.
    pub fn outlines(&self) -> Vec<Vec<Point>> {
        match self {
            Geometry::Point(_) | Geometry::MultiPoint(_) => Vec::new(),
            Geometry::LineString(points) => vec![points.clone()],
            Geometry::MultiLineString(lines) => lines.clone(),
            Geometry::Polygon(rings) => rings.iter().map(|r| closed(r)).collect(),
            Geometry::MultiPolygon(polygons) => polygons
                .iter()
                .flat_map(|rings| rings.iter().map(|r| closed(r)))
                .collect(),
        }
    }

    /// The points to draw as sprites: the point geometries, and nothing else.
    pub fn markers(&self) -> Vec<Point> {
        match self {
            Geometry::Point(p) => vec![*p],
            Geometry::MultiPoint(points) => points.clone(),
            _ => Vec::new(),
        }
    }

    /// Is this a geometry with no area — a point set or an open path?
    pub fn is_puncta(&self) -> bool {
        matches!(self, Geometry::Point(_) | Geometry::MultiPoint(_))
    }

    /// Total unsigned area, by the shoelace formula, holes subtracted.
    ///
    /// Used to order overlapping hits: the smallest thing containing a click is
    /// the one meant. Zero for points and lines, which therefore always win.
    pub fn area(&self) -> f64 {
        self.polygons()
            .iter()
            .map(|rings| {
                rings
                    .iter()
                    .enumerate()
                    .map(|(index, ring)| {
                        let area = ring_area(ring).abs();
                        if index == 0 {
                            area
                        } else {
                            -area
                        }
                    })
                    .sum::<f64>()
                    .max(0.0)
            })
            .sum()
    }

    /// Is `(x, y)` inside, or within `pad` world pixels of, this geometry?
    ///
    /// The padding is what makes a point or a line clickable at all: neither
    /// has any area, and a click is never exactly on a coordinate.
    pub fn contains(&self, x: f64, y: f64, pad: f64) -> bool {
        // Anything within the pad of a drawn coordinate or edge counts as a hit,
        // whatever the shape — so the border of a filled region is grabbable
        // from either side.
        let mut near = false;
        self.for_each_point(&mut |p| {
            near |= (p[0] - x).abs() <= pad && (p[1] - y).abs() <= pad;
        });
        if near {
            return true;
        }
        for path in self.outlines() {
            for segment in path.windows(2) {
                if distance_to_segment(x, y, segment[0], segment[1]) <= pad {
                    return true;
                }
            }
        }
        self.polygons().iter().any(|rings| inside(rings, x, y))
    }

    /// Move every coordinate by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.map_points(&mut |p| [p[0] + dx, p[1] + dy]);
    }

    /// Scale about `(ox, oy)` — what a corner drag does to a whole shape.
    ///
    /// A scale of exactly 1 is left alone rather than computed: `ox + (p - ox)`
    /// is not always `p` in floating point, and a resize that moved nothing
    /// should move nothing.
    pub fn scale_about(&mut self, ox: f64, oy: f64, sx: f64, sy: f64) {
        if sx == 1.0 && sy == 1.0 {
            return;
        }
        self.map_points(&mut |p| {
            [
                if sx == 1.0 {
                    p[0]
                } else {
                    ox + (p[0] - ox) * sx
                },
                if sy == 1.0 {
                    p[1]
                } else {
                    oy + (p[1] - oy) * sy
                },
            ]
        });
    }

    /// Every editable path — polygon rings and line strings — in the order
    /// [`Geometry::outlines`] produces them, but *open*: the repeated closing
    /// vertex of a ring is not a separate thing to edit.
    ///
    /// Editing addresses a vertex as `(path, index)` into this, so the canvas's
    /// handles and the edit that follows are numbered the same way.
    pub fn paths_mut(&mut self) -> Vec<&mut Vec<Point>> {
        match self {
            Geometry::Point(_) | Geometry::MultiPoint(_) => Vec::new(),
            Geometry::LineString(points) => vec![points],
            Geometry::MultiLineString(lines) => lines.iter_mut().collect(),
            Geometry::Polygon(rings) => rings.iter_mut().collect(),
            Geometry::MultiPolygon(polygons) => polygons.iter_mut().flatten().collect(),
        }
    }

    /// Is this path a closed ring — its last vertex repeating its first?
    fn is_ring(path: &[Point]) -> bool {
        path.len() > 1 && path.first() == path.last()
    }

    /// Move one vertex by `(dx, dy)`.
    ///
    /// A closed ring repeats its first vertex last; moving one end moves the
    /// other, or the ring springs open at the seam.
    pub fn move_vertex(&mut self, path: usize, vertex: usize, dx: f64, dy: f64) -> bool {
        let Some(ring) = self.paths_mut().into_iter().nth(path) else {
            return false;
        };
        let Some(point) = ring.get(vertex).copied() else {
            return false;
        };
        // Asked *before* the move: once one end has shifted the ring no longer
        // looks closed, and the seam would be left open.
        let closed = Geometry::is_ring(ring);
        let last = ring.len() - 1;
        let moved = [point[0] + dx, point[1] + dy];
        ring[vertex] = moved;
        if closed && (vertex == 0 || vertex == last) {
            ring[0] = moved;
            ring[last] = moved;
        }
        true
    }

    /// Add a vertex at `at`, just after `vertex` on `path`.
    pub fn insert_vertex(&mut self, path: usize, vertex: usize, at: Point) -> bool {
        let Some(ring) = self.paths_mut().into_iter().nth(path) else {
            return false;
        };
        if vertex >= ring.len() {
            return false;
        }
        ring.insert(vertex + 1, at);
        true
    }

    /// Remove one vertex, refusing to take a shape below the minimum that keeps
    /// it one: three corners for a ring, two ends for a line.
    pub fn remove_vertex(&mut self, path: usize, vertex: usize) -> bool {
        let Some(ring) = self.paths_mut().into_iter().nth(path) else {
            return false;
        };
        let closed = Geometry::is_ring(ring);
        let corners = if closed { ring.len() - 1 } else { ring.len() };
        if corners <= if closed { 3 } else { 2 } || vertex >= ring.len() {
            return false;
        }
        ring.remove(vertex);
        // The seam has to stay a seam: removing either end leaves the ring
        // ending on a vertex that is no longer its first.
        if closed {
            let last = ring.len() - 1;
            ring[last] = ring[0];
        }
        true
    }

    fn map_points(&mut self, f: &mut impl FnMut(Point) -> Point) {
        match self {
            Geometry::Point(p) => *p = f(*p),
            Geometry::MultiPoint(points) | Geometry::LineString(points) => {
                points.iter_mut().for_each(|p| *p = f(*p))
            }
            Geometry::MultiLineString(lines) => lines.iter_mut().flatten().for_each(|p| *p = f(*p)),
            Geometry::Polygon(rings) => rings.iter_mut().flatten().for_each(|p| *p = f(*p)),
            Geometry::MultiPolygon(polygons) => polygons
                .iter_mut()
                .flatten()
                .flatten()
                .for_each(|p| *p = f(*p)),
        }
    }
}
