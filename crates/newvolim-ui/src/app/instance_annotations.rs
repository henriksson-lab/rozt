//! Native annotations remain attached to their source; display copies are view-local.
use super::*;
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AnnotationDatasetSource {
    pub dataset_id: String,
    pub source_revision: String,
    pub layers: Vec<AnnotationLayer>,
}
#[derive(serde::Deserialize)]
struct Sources {
    sources: Vec<AnnotationDatasetSource>,
}

impl Session {
    pub(super) fn annotation_visible_for(self, instance: &str, layer: u64, default: bool) -> bool {
        self.annotations
            .visibility
            .get_untracked()
            .get(&format!("annotation:{instance}:{layer}"))
            .copied()
            .unwrap_or(default)
    }
    pub(super) fn annotation_image(self) -> Option<LayerChannelSummary> {
        let instance = self.annotations.instance.get_untracked();
        self.workspace
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.instance_id == instance)
    }
    pub(super) fn annotation_dataset_id(self) -> Option<String> {
        self.annotation_image()
            .map(|l| l.dataset_id)
            .or_else(|| self.dataset.get_untracked())
    }
    pub(super) fn refresh_peer_annotations(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = format!(
            "{}/instances",
            annotation_layers_url(&self.origin.get_untracked(), &dataset)
        );
        spawn_local(async move {
            match get_json::<Sources>(&url).await {
                Ok(sources) if self.dataset.get_untracked().as_ref() == Some(&dataset) => {
                    self.annotations.peers.update(|held| {
                        let mut incoming = sources.sources;
                        for source in &mut incoming {
                            if let Some(old) = held.iter().find(|h| {
                                h.dataset_id == source.dataset_id
                                    && h.source_revision == source.source_revision
                            }) {
                                for layer in old.layers.iter().filter(|l| l.dirty) {
                                    if let Some(row) =
                                        source.layers.iter_mut().find(|r| r.id == layer.id)
                                    {
                                        if !row.dirty {
                                            *row = layer.clone();
                                        }
                                    } else {
                                        source.layers.push(layer.clone());
                                    }
                                }
                            }
                        }
                        *held = incoming;
                    })
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
        });
    }
    pub(super) fn annotation_pointer_xyz(self, plane: Plane, uv: [f64; 2]) -> [f64; 3] {
        let cut = self.workspace.crosshair.get_untracked()[plane.axes().2] as f64;
        let mut reference_xyz = plane.frame().plane_to_xyz(uv, cut);
        let (h, v, _) = plane.axes();
        reference_xyz[h] -= 0.5;
        reference_xyz[v] -= 0.5;
        let layers = self.workspace.layers.get_untracked();
        let Some(reference) = layers.iter().find(|l| l.layer_id == 0) else {
            return reference_xyz;
        };
        self.annotation_image().map_or(reference_xyz, |owner| {
            owner
                .transform
                .world_to_voxel(reference.transform.voxel_to_world(reference_xyz))
        })
    }
    fn display_copy_for(
        self,
        mut item: Annotation,
        image: &LayerChannelSummary,
    ) -> Option<Annotation> {
        if !image.visible {
            return None;
        }
        let reference = self
            .workspace
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == 0)?;
        if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = item.semantic.as_mut() {
            if graph.coordinate_system.dataset_id != image.dataset_id
                || graph.coordinate_system.source_revision != image.source_revision
            {
                return None;
            }
            *graph = graph.mapped_positions(|p| {
                reference
                    .transform
                    .world_to_voxel(image.transform.voxel_to_world(p))
            });
        } else if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
            item.semantic.as_mut()
        {
            if let LandmarkPosition::D2 { coordinates } = landmark.position {
                if image.layer_id != 0 || !effective_placement(image).is_identity() {
                    landmark.position = LandmarkPosition::D3 {
                        coordinates: [coordinates[0], coordinates[1], 0.],
                    };
                }
            }
            if let LandmarkPosition::D3 { coordinates } = &mut landmark.position {
                *coordinates = reference
                    .transform
                    .world_to_voxel(image.transform.voxel_to_world(*coordinates));
                // The SVG canvas addresses pixel edges. Keep cut coordinates in voxel centres.
            }
        } else if image.layer_id != 0 || !effective_placement(image).is_identity() {
            // Arbitrary oblique ROI contours are rendered by the 3D scene overlay, not as an
            // incorrect unrotated 2D path. Typed 3D landmarks work in every plane below.
            return None;
        }
        Some(item)
    }
    pub(super) fn annotation_display_copy(self, item: Annotation) -> Option<Annotation> {
        self.display_copy_for(item, &self.annotation_image()?)
    }
    pub(super) fn switch_annotation_image(self, instance: String) -> bool {
        if self.annotations.create_inflight.get_value() {
            self.fail("Wait for the annotation layer to finish loading before switching source");
            return false;
        }
        self.annotations
            .landmark_pick_generation
            .update_value(|g| *g = g.wrapping_add(1));
        self.annotations.landmark_pick_inflight.set(false);
        self.preserve_annotation_source();
        self.annotations.instance.set(instance.clone());
        let native = self
            .workspace
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.instance_id == instance)
            .and_then(|image| {
                self.annotations
                    .peers
                    .get_untracked()
                    .into_iter()
                    .find(|s| s.dataset_id == image.dataset_id)
            })
            .map(|source| source.layers)
            .unwrap_or_default();
        self.annotations.layers.set(
            native
                .into_iter()
                .map(|mut l| {
                    l.visible = self.annotation_visible_for(&instance, l.id, l.visible);
                    l
                })
                .collect(),
        );
        self.annotations.styles.set_value(HashMap::new());
        self.annotations.undo.set_value(Vec::new());
        self.annotations.layer.set(None);
        self.annotations.selected.set(None);
        self.refresh_annotations();
        true
    }
}

#[component]
pub(super) fn AnnotationSourceControl(landmarks: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <label>{if landmarks {"Landmark source image"} else {"Annotation source image"}}
            <select aria-label=if landmarks {"Landmark source image"} else {"Annotation source image"} on:change=move |e| { if session.activate_annotation_editor(landmarks) { session.switch_annotation_image(event_target_value(&e)); } }>
                {move || session.workspace.layers.get().into_iter().map(|l| {
                    let id = l.instance_id.clone();
                    view! { <option value=l.instance_id prop:selected=move || session.editor_target(landmarks).instance == id>{l.dataset_id}</option> }
                }).collect_view()}
            </select>
        </label>
    }
}

#[component]
pub(super) fn PeerAnnotations(plane: Plane, scale: f64) -> impl IntoView {
    let session = expect_context::<Session>();
    move || {
        let _ = session.annotations.visibility.get();
        let active = session.annotations.instance.get();
        let images = session.workspace.layers.get();
        let sources = session.annotations.peers.get();
        let cut = session.workspace.crosshair.get()[plane.axes().2] as f64;
        let time = session.workspace.timepoint.get() as i32;
        let mut points = Vec::new();
        for image in images
            .iter()
            .filter(|i| i.visible && i.instance_id != active)
        {
            let Some(source) = sources.iter().find(|s| {
                s.dataset_id == image.dataset_id && s.source_revision == image.source_revision
            }) else {
                continue;
            };
            let color = image
                .channels
                .first()
                .map(|c| c.color_srgb)
                .unwrap_or([180, 200, 255]);
            for layer in source
                .layers
                .iter()
                .filter(|l| session.annotation_visible_for(&image.instance_id, l.id, l.visible))
            {
                for native in &layer.annotations {
                    if native.semantic.is_none() {
                        continue;
                    }
                    let is_graph = matches!(
                        native.semantic,
                        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
                    );
                    let Some(mut display) = session.display_copy_for(native.clone(), image) else {
                        continue;
                    };
                    let Some(geometry) = landmark_plane_geometry(
                        &display,
                        plane,
                        cut,
                        time,
                        session.annotations.slab.get().max(0.5),
                    ) else {
                        continue;
                    };
                    display.geometry = geometry;
                    points.push((
                        annotation_svg_path(&display.geometry, 6.0 / scale),
                        if is_graph {
                            native.effective_color().unwrap_or(color)
                        } else {
                            color
                        },
                        is_graph,
                        native.name.clone().unwrap_or_else(|| native.id.to_string()),
                        image.instance_id.clone(),
                        layer.id,
                        native.id,
                    ));
                }
            }
        }
        points.into_iter().map(|(path, color, is_graph, name, instance, layer, id)| view! {
            <g><title>{name}</title><path class="annotation-shape" style:pointer-events="stroke" d=path fill="none" stroke=format!("rgb({},{},{})", color[0],color[1],color[2]) stroke-width=(2.0/scale).to_string() stroke-linecap="round" stroke-linejoin="round"
                on:pointerdown=|e: web_sys::PointerEvent| e.stop_propagation()
                on:click=move |e: web_sys::MouseEvent| {
                    e.stop_propagation();
                    if session.activate_annotation_editor(!is_graph) && session.switch_annotation_image(instance.clone()) {
                        session.select_annotation_layer(Some(layer));
                        session.annotations.selected.set(Some(id));
                        session.annotations.tool.set(if is_graph { AnnotationTool::Select } else { AnnotationTool::LandmarkSelect });
                    }
                }/></g>
        }).collect_view()
    }
}

pub(super) fn landmark_plane_geometry(
    item: &Annotation,
    plane: Plane,
    cut: f64,
    time: i32,
    slab: f64,
) -> Option<Geometry> {
    let mut geometry = item.geometry_in_orthogonal_plane(plane, cut, time, slab)?;
    if matches!(
        item.semantic,
        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
    ) {
        geometry.translate(0.5, 0.5);
        return Some(geometry);
    }
    if item.semantic.is_some() {
        match geometry {
            Geometry::Point(p) => Some(Geometry::Point(p.map(|x| x + 0.5))),
            other => Some(other),
        }
    } else {
        Some(geometry)
    }
}
