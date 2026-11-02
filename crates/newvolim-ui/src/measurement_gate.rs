//! Pure measurement-gate transitions. Browser request cancellation is an adapter concern.

use newvolim_protocol::{
    GateClause, GateDefinition, GatePlotKind, GatePlotResponse, ObjectSummary, PolygonGate,
    RangeGate,
};

#[derive(Clone, Debug, PartialEq)]
pub enum GatePlotSpec {
    Histogram {
        x: String,
    },
    Scatter {
        x: String,
        y: String,
        color: Option<String>,
    },
}

impl GatePlotSpec {
    pub fn kind(&self) -> GatePlotKind {
        match self {
            Self::Histogram { .. } => GatePlotKind::Histogram,
            Self::Scatter { .. } => GatePlotKind::Scatter,
        }
    }

    pub fn x(&self) -> &str {
        match self {
            Self::Histogram { x } | Self::Scatter { x, .. } => x,
        }
    }

    pub fn y(&self) -> Option<&str> {
        match self {
            Self::Histogram { .. } => None,
            Self::Scatter { y, .. } => Some(y),
        }
    }

    pub fn color(&self) -> Option<&str> {
        match self {
            Self::Histogram { .. } => None,
            Self::Scatter { color, .. } => color.as_deref(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MeasurementLut {
    #[default]
    Viridis,
    Cividis,
    Magma,
    BlueOrange,
    Grayscale,
}

impl MeasurementLut {
    pub fn from_id(value: &str) -> Self {
        match value {
            "cividis" => Self::Cividis,
            "magma" => Self::Magma,
            "blue-orange" => Self::BlueOrange,
            "grayscale" => Self::Grayscale,
            _ => Self::Viridis,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateEditorState {
    pub object_name: String,
    pub plot: GatePlotSpec,
    pub lut: MeasurementLut,
    pub gate: GateDefinition,
    pub response: Option<GatePlotResponse>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectDisplayMode {
    All,
    Toggled,
    Gated,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateSnapshot {
    pub gate: GateDefinition,
    pub request_generation: u64,
    pub loading: bool,
    pub error: Option<String>,
}

impl Default for GateSnapshot {
    fn default() -> Self {
        Self {
            gate: GateDefinition::default(),
            request_generation: 0,
            loading: false,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GateCommand {
    RequestStarted {
        generation: u64,
    },
    RequestFinished {
        generation: u64,
        error: Option<String>,
    },
    RangeSet {
        column: String,
        values: [f64; 2],
        additive: bool,
    },
    PolygonSet {
        x: String,
        y: String,
        vertices: Vec<[f64; 2]>,
        additive: bool,
    },
    ClauseRemoved(usize),
}

impl GateSnapshot {
    pub fn apply(&self, command: GateCommand) -> Self {
        let mut next = self.clone();
        match command {
            GateCommand::RequestStarted { generation } => {
                next.request_generation = generation;
                next.loading = true;
                next.error = None;
            }
            GateCommand::RequestFinished { generation, error } => {
                if generation == next.request_generation {
                    next.loading = false;
                    next.error = error;
                }
            }
            GateCommand::RangeSet {
                column,
                values,
                additive,
            } => {
                if additive {
                    next.gate.all.retain(|clause| !matches!(clause, GateClause::Range { range } if range.column == column));
                } else {
                    next.gate.all.clear();
                }
                next.gate.all.push(GateClause::Range {
                    range: RangeGate {
                        column,
                        min: values[0].min(values[1]),
                        max: values[0].max(values[1]),
                    },
                });
            }
            GateCommand::PolygonSet {
                x,
                y,
                vertices,
                additive,
            } => {
                if additive {
                    next.gate.all.retain(|clause| !matches!(clause, GateClause::Polygon { polygon } if polygon.x == x && polygon.y == y));
                } else {
                    next.gate.all.clear();
                }
                next.gate.all.push(GateClause::Polygon {
                    polygon: PolygonGate { x, y, vertices },
                });
            }
            GateCommand::ClauseRemoved(index) => {
                if index < next.gate.all.len() {
                    next.gate.all.remove(index);
                }
            }
        }
        next
    }
}

pub fn apply_gate_command(gate: &mut GateDefinition, command: GateCommand) {
    let snapshot = GateSnapshot {
        gate: std::mem::take(gate),
        ..Default::default()
    }
    .apply(command);
    *gate = snapshot.gate;
}

pub fn accepts_completion(current_generation: u64, completion_generation: u64) -> bool {
    current_generation == completion_generation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_gate_replaces_by_default_and_shift_adds() {
        let one = GateSnapshot::default().apply(GateCommand::RangeSet {
            column: "a".into(),
            values: [4.0, 2.0],
            additive: false,
        });
        let two = one.apply(GateCommand::RangeSet {
            column: "b".into(),
            values: [1.0, 3.0],
            additive: true,
        });
        assert_eq!(two.gate.all.len(), 2);
        let replaced = two.apply(GateCommand::PolygonSet {
            x: "x".into(),
            y: "y".into(),
            vertices: vec![],
            additive: false,
        });
        assert_eq!(replaced.gate.all.len(), 1);
    }

    #[test]
    fn stale_completion_cannot_stop_current_request() {
        let state = GateSnapshot::default()
            .apply(GateCommand::RequestStarted { generation: 1 })
            .apply(GateCommand::RequestStarted { generation: 2 })
            .apply(GateCommand::RequestFinished {
                generation: 1,
                error: Some("old".into()),
            });
        assert!(state.loading);
        assert_eq!(state.request_generation, 2);
        assert_eq!(state.error, None);
    }
}

/// The numeric column that holds each object's voxel count, if the table has a conventional one
/// (`size`, `voxels`, `voxel_count`, `num_voxels`, `pixel_count`): 3D markers are sized by it.
pub fn default_size_column(summary: &ObjectSummary) -> Option<usize> {
    ["size", "voxels", "voxel_count", "num_voxels", "pixel_count"]
        .iter()
        .find_map(|wanted| {
            summary
                .columns
                .iter()
                .position(|column| column.numeric && column.name.eq_ignore_ascii_case(wanted))
        })
}
