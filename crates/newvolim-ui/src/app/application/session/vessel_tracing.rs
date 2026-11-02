use super::Session;
use crate::app::core::annotation_geometry::annotation_svg_path;
use crate::app::features::annotations::instance_annotations;
use crate::app::services::feature_store::FeatureDomainCommand;
use crate::app::services::http_client::post_route;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use crate::vessel_workspace::TraceWorkspace;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{AnnotationLayerKind, OrthogonalPlane as Plane};
use newvolim_protocol::{AnnotationSemantic, TraceGraphData};
use newvolim_scene::authoring::Annotation;
impl Session {
    pub(in crate::app) fn trace_invalidate(self) {
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::InvalidateVessel);
    }

    pub(in crate::app) fn trace_crosshair(self) -> [f64; 3] {
        let p = self.resources.workspace().crosshair.get_untracked();
        self.annotation_pointer_xyz(Plane::Xy, [p[0] as f64 + 0.5, p[1] as f64 + 0.5])
    }
    pub(in crate::app) fn trace_bind(self) -> bool {
        if self.resources.workspace().timepoint_count.get_untracked() > 1 {
            self.fail("Vessel tracing currently supports static single-timepoint sources only");
            return false;
        }
        let Some(image) = self.annotation_image() else {
            return false;
        };
        let instance = self.resources.annotations().instance.get_untracked();
        let old = self.resources.features().vessel_trace().get_untracked();
        if old.dataset != image.dataset_id
            || old.revision != image.source_revision
            || old.instance != instance
        {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::BindVesselWorkspace(TraceWorkspace {
                    dataset: image.dataset_id,
                    revision: image.source_revision,
                    instance,
                    generation: old.generation + 1,
                    ..Default::default()
                }));
        }
        true
    }
    pub(in crate::app) fn trace_run(
        self,
        margin: u32,
        threshold: f64,
        dark: bool,
        low: f64,
        high: f64,
        channel: u32,
        floor: f64,
        wall: bool,
        wall_search: u32,
        tolerance: f64,
        branch_search: f64,
    ) {
        if !self.trace_bind() {
            return;
        }
        let state = self.resources.features().vessel_trace().get_untracked();
        if state.busy {
            return;
        }
        let generation = state.generation + 1;
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::BeginVesselPreview(generation));
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::VesselTracingPreview,
        >(
            &self.identity.origin().get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: state.dataset.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let existing = state
            .edit
            .as_ref()
            .filter(|(_, _, edge, _)| edge.is_empty())
            .map(|(_, _, _, g)| g);
        let body = newvolim_api_contracts::endpoints::VesselTracingPreviewRequest {
            required_points: state.required.clone(),
            required_point_tolerance_voxels: tolerance,
            branch_search_voxels: branch_search,
            existing_graph: existing.cloned(),
            source_revision: state.revision.clone(),
            source_group: state.sources.clone(),
            target_groups: state.targets.clone(),
            margin_voxels: [margin, margin, margin],
            channel,
            timepoint: self.resources.workspace().timepoint.get_untracked(),
            dark_lumen: dark,
            allowed_intensity_floor: floor,
            require_wall_support: wall,
            wall_search_voxels: wall_search,
            intensity_range: [low, high],
            background_threshold: threshold,
        };
        spawn_local(async move {
            let response = match target {
                Ok(target) => post_route(&target, &body).await,
                Err(error) => Err(error.into()),
            };
            let current = self.resources.features().vessel_trace().get_untracked();
            if current.generation != generation
                || current.dataset != state.dataset
                || current.revision != state.revision
            {
                return;
            }
            match response {
                Ok(graph) => {
                    self.resources.features().dispatch_domain(
                        FeatureDomainCommand::CompleteVesselPreview {
                            generation,
                            preview: Some(graph),
                        },
                    );
                    self.set_ui_status(
                        "Trace preview ready. Inspect all planes, then explicitly Apply.",
                    );
                }
                Err(e) => {
                    self.resources.features().dispatch_domain(
                        FeatureDomainCommand::CompleteVesselPreview {
                            generation,
                            preview: None,
                        },
                    );
                    self.fail(e.to_string())
                }
            }
        });
    }
    pub(in crate::app) fn trace_apply(self, replace: bool) {
        let state = self.resources.features().vessel_trace().get_untracked();
        let Some(preview) = state.preview.clone() else {
            return;
        };
        if self.resources.annotations().instance.get_untracked() != state.instance
            || self.annotation_dataset_id().as_deref() != Some(&state.dataset)
            || self
                .annotation_image()
                .is_none_or(|i| i.source_revision != state.revision)
        {
            self.fail("Trace source changed; regenerate preview");
            return;
        }
        let Some(layer) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| {
                Some(l.id) == self.resources.annotations().layer.get_untracked()
                    && l.kind == AnnotationLayerKind::Annotation
            })
        else {
            self.fail("Choose an ordinary annotation layer in Annotate before Apply");
            return;
        };
        if replace {
            let Some((original_layer, id, edge, original)) = state.edit else {
                return;
            };
            if layer.id != original_layer
                || self.resources.annotations().selected.get_untracked() != Some(id)
            {
                self.fail("Selected graph/layer changed; reload edge endpoints");
                return;
            }
            let Some(mut item) = layer
                .annotations
                .into_iter()
                .find(|a| a.id == id && !a.locked)
            else {
                self.fail("Original graph absent or locked");
                return;
            };
            let Some(AnnotationSemantic::Graph(current)) = &item.semantic else {
                return;
            };
            if current != &original {
                self.fail("Graph changed after tracing; reload its endpoints");
                return;
            }
            if !edge.is_empty() && preview.edges.len() != 1 {
                self.fail("Edge replacement requires one target group");
                return;
            }
            let updated = if edge.is_empty() {
                preview
            } else {
                match newvolim_scene::graph_annotation::replace_edge_path(
                    &current,
                    &edge,
                    preview.edges[0].points.clone(),
                ) {
                    Ok(g) => g,
                    Err(e) => {
                        self.fail(e.to_string());
                        return;
                    }
                }
            };
            item.semantic = Some(AnnotationSemantic::Graph(updated));
            self.update_annotation(item);
        } else {
            let item = Annotation {
                semantic: Some(AnnotationSemantic::Graph(preview)),
                name: Some("Vessel trace".into()),
                label: "Vessel".into(),
                dense_region: false,
                color: Some([255, 190, 40]),
                ..Default::default()
            };
            self.add_annotation(item);
        }
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::ClearVesselPreview);
    }
    pub(in crate::app) fn trace_load_edge(self, edge_id: String) {
        if !self.trace_bind() {
            return;
        }
        let Some(item) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| Some(l.id) == self.resources.annotations().layer.get_untracked())
            .and_then(|l| {
                l.annotations.into_iter().find(|a| {
                    Some(a.id) == self.resources.annotations().selected.get_untracked() && !a.locked
                })
            })
        else {
            self.fail("Select an unlocked ordinary graph annotation first");
            return;
        };
        let Some(AnnotationSemantic::Graph(g)) = item.semantic else {
            self.fail("Selected annotation is not a graph");
            return;
        };
        let state = self.resources.features().vessel_trace().get_untracked();
        if g.coordinate_system.dataset_id != state.dataset
            || g.coordinate_system.source_revision != state.revision
            || g.coordinate_system.space
                != newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter
            || g.coordinate_system.axes
                != vec![
                    newvolim_protocol::Axis3::X,
                    newvolim_protocol::Axis3::Y,
                    newvolim_protocol::Axis3::Z,
                ]
        {
            self.fail("Graph coordinate frame or source revision does not match selected source");
            return;
        }
        if edge_id.is_empty() {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::LoadVesselEdit {
                    sources: Vec::new(),
                    targets: Vec::new(),
                    edit: (
                        self.resources.annotations().layer.get_untracked().unwrap(),
                        item.id,
                        String::new(),
                        g,
                    ),
                });
            return;
        }
        let Some(edge) = g.edges.iter().find(|e| e.id == edge_id) else {
            self.fail("Edge ID not present in selected graph");
            return;
        };
        let Some(a) = g
            .nodes
            .iter()
            .find(|n| n.id == edge.source)
            .map(|n| n.position)
        else {
            return;
        };
        let Some(b) = g
            .nodes
            .iter()
            .find(|n| n.id == edge.target)
            .map(|n| n.position)
        else {
            return;
        };
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::LoadVesselEdit {
                sources: vec![a],
                targets: vec![vec![b]],
                edit: (
                    self.resources.annotations().layer.get_untracked().unwrap(),
                    item.id,
                    edge_id,
                    g,
                ),
            });
    }
}
