use crate::{metadata::Multiscale, AffineTransform, TransformError};
use std::collections::{HashSet, VecDeque};

/// A named-coordinate-system graph. Edges are directed because an affine transform is not
/// necessarily invertible (for example, a projection or displacement-derived transform).
#[derive(Clone, Debug, Default)]
pub struct TransformGraph {
    systems: HashSet<String>,
    edges: Vec<TransformEdge>,
}

#[derive(Clone, Debug)]
pub struct TransformEdge {
    pub from: String,
    pub to: String,
    pub transform: AffineTransform,
}

impl TransformGraph {
    pub fn add_system(&mut self, name: impl Into<String>) -> Result<(), TransformError> {
        let name = name.into();
        if name.is_empty() {
            return Err(TransformError::EmptyCoordinateSystem);
        }
        self.systems.insert(name);
        Ok(())
    }

    pub fn add_edge(&mut self, edge: TransformEdge) -> Result<(), TransformError> {
        if !self.systems.contains(&edge.from) || !self.systems.contains(&edge.to) {
            return Err(TransformError::UnknownCoordinateSystem);
        }
        self.edges.push(edge);
        Ok(())
    }

    /// Finds a directed route and returns its composed transform.
    pub fn transform(&self, from: &str, to: &str) -> Result<AffineTransform, TransformError> {
        if !self.systems.contains(from) || !self.systems.contains(to) {
            return Err(TransformError::UnknownCoordinateSystem);
        }
        if from == to {
            let dimensions = self
                .edges
                .iter()
                .find(|edge| edge.from == from || edge.to == from)
                .map(|edge| edge.transform.dimensions())
                .ok_or(TransformError::DimensionUnknown)?;
            return Ok(AffineTransform::identity(dimensions));
        }

        let mut queue: VecDeque<(String, Option<AffineTransform>)> =
            VecDeque::from([(from.to_owned(), None)]);
        let mut visited = HashSet::from([from.to_owned()]);
        while let Some((system, accumulated)) = queue.pop_front() {
            for edge in self.edges.iter().filter(|edge| edge.from == system) {
                let transform = match accumulated.as_ref() {
                    Some(previous) => previous.then(&edge.transform)?,
                    None => edge.transform.clone(),
                };
                if edge.to == to {
                    return Ok(transform);
                }
                if visited.insert(edge.to.clone()) {
                    queue.push_back((edge.to.clone(), Some(transform)));
                }
            }
        }
        Err(TransformError::NoTransformPath {
            from: from.to_owned(),
            to: to.to_owned(),
        })
    }
}

/// Composes a level's transform first, then the transform shared by all levels in a multiscale.
pub fn level_transform(
    multiscale: &Multiscale,
    level: usize,
) -> Result<AffineTransform, TransformError> {
    let dataset = multiscale
        .datasets
        .get(level)
        .ok_or(TransformError::UnknownLevel(level))?;
    let dimensions = multiscale.axes.len();
    let local = AffineTransform::from_operations(dimensions, &dataset.coordinate_transformations)?;
    let shared =
        AffineTransform::from_operations(dimensions, &multiscale.coordinate_transformations)?;
    local.then(&shared)
}
