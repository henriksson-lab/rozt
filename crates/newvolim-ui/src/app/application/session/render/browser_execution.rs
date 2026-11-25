use super::{
    super::requests::WorkspaceRequestController, browser_failure::BrowserRenderFailure,
    scene_request::SceneRequestBuilder,
};
use crate::app::application::session::shell_controller::SessionShellController;
use crate::app::core::{
    browser_error::js_error, camera::Camera, render_identity::VolumePresentationKey,
    workspace_request::WorkspaceRequestIdentity,
};
use crate::app::services::{
    browser_gpu::{
        dispatch_on_gpu, install_shader, projected_annotations_from_words, scene_webgpu_present,
    },
    chunk_transport::fetch_chunks,
    http_client::{get_route, get_route_bytes, post_route},
    measurement_store::{MeasurementCommand, MeasurementDomainStore, ObjectMarkerCacheKey},
    render_store::{chunk_cache_words, RenderStore},
};
use crate::dataset_workspace::DatasetTabId;
use crate::lifecycle::RequestToken;
use newvolim_protocol::{
    LayerChannelSummary, MovieLayerState, ObjectOverlayRequest, RenderClientId, RenderStreamId,
    SelectedLabel3dRequest, TileDisplayRecipe,
};
use std::{collections::HashMap, rc::Rc, sync::Arc};

/// Immutable scene inputs and narrow state owners captured for one browser-render execution.
/// Camera motion can supersede this value, but cannot redirect its completions into another tab.
pub(super) struct BrowserFrameExecution {
    pub(super) workspace_requests: WorkspaceRequestController,
    pub(super) render: RenderStore,
    pub(super) measurements: MeasurementDomainStore,
    pub(super) shell: SessionShellController,
    pub(super) render_stream: RenderStreamId,
    pub(super) render_client: RenderClientId,
    pub(super) tab: DatasetTabId,
    pub(super) layers: Vec<LayerChannelSummary>,
    pub(super) timepoint: u32,
    pub(super) excluded_channels: Vec<(u64, u32)>,
    pub(super) isosurfaces: Vec<(u64, u32, f32)>,
    pub(super) scene_layers: Vec<MovieLayerState>,
    pub(super) object_overlays: Vec<ObjectOverlayRequest>,
    pub(super) selected_labels: Vec<SelectedLabel3dRequest>,
    pub(super) instance_markers: Option<Arc<newvolim_residency::points::MarkerSet>>,
    pub(super) presentation_revision: u64,
    pub(super) current_key: Rc<dyn Fn() -> VolumePresentationKey>,
}

impl BrowserFrameExecution {
    /// One frame by client-side residency: the plan and its locally expanded rays, then dispatch,
    /// read the misses, fetch only those chunks, and dispatch again until nothing is missed;
    /// a level whose working set exceeds the pages is replaced by a coarser one. The chunk
    /// cache survives into the next frame.
    pub(super) async fn execute(
        self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        image_volume_visible: bool,
        lifecycle_token: RequestToken,
        expected_key: VolumePresentationKey,
        identity: WorkspaceRequestIdentity,
    ) -> Result<String, BrowserRenderFailure> {
        use newvolim_residency::{ChunkCache, ClientResidency, ScenePlan, StepOutcome};
        let authorities =
            crate::transport::render::layer_source_authorities(&self.layers, self.timepoint)?;
        let image_recipe = TileDisplayRecipe::from_layers(&self.layers, &HashMap::new());
        install_shader()?;
        let (plan_target, plan_body) = SceneRequestBuilder::plan(
            origin,
            dataset,
            width,
            height,
            camera.zoom,
            camera.orientation,
            focus_xyz,
            &self.excluded_channels,
            &self.isosurfaces,
            None,
            &image_recipe,
            &authorities,
            self.timepoint,
        )?;
        let plan: ScenePlan = post_route(&plan_target, &plan_body)
            .await
            .map_err(BrowserRenderFailure::from_route)?;
        if !self.workspace_requests.accepts(&identity) {
            return Err("browser volume owner was superseded".into());
        }
        // Every image layer hidden: the plan carries only the camera. Draw the overlays on an
        // empty frame of the same geometry.
        if !image_volume_visible || plan.layers.is_empty() {
            let (rgba, depths) = newvolim_residency::points::empty_frame(width, height);
            let drawn = self
                .composite_browser_overlays(
                    origin,
                    dataset,
                    canvas,
                    width,
                    height,
                    camera,
                    focus_xyz,
                    &plan,
                    rgba,
                    depths,
                    None,
                    lifecycle_token,
                    expected_key.clone(),
                    &identity,
                )
                .await?;
            if !self.workspace_requests.accepts(&identity) {
                return Err("browser volume owner was superseded".into());
            }
            return Ok(format!("Image volume hidden · overlays only{drawn}"));
        }
        let mut ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
        let cache = self
            .render
            .chunk_cache()
            .unwrap_or_else(|| ChunkCache::new(chunk_cache_words()));
        let mut client = ClientResidency::new(plan, &ray_words, cache)?;
        // Filled imported surfaces belong in the ray march: volume in front attenuates them and
        // they attenuate volume behind. Other primitives remain screen overlays.
        let projection_target = SceneRequestBuilder::annotation_projection(
            origin,
            dataset,
            width,
            height,
            camera.zoom,
            camera.orientation,
            focus_xyz,
            &image_recipe,
            &self.scene_layers,
        )?;
        let projection_words: Vec<u32> = get_route(&projection_target)
            .await
            .map_err(BrowserRenderFailure::from_route)?;
        if !self.workspace_requests.accepts(&identity) {
            return Err("browser volume owner was superseded".into());
        }
        let projected_primitives = projected_annotations_from_words(&projection_words)?;
        let (surface_primitives, overlay_primitives): (Vec<_>, Vec<_>) =
            projected_primitives.into_iter().partition(|primitive| {
                primitive.kind() == palace_core::gpu::ProjectedPrimitiveKind::Triangle
                    && primitive.annotation_id() > (1_u32 << 31)
            });
        let surface_events =
            palace_core::gpu::projected_triangle_surface_events(width, height, &surface_primitives)
                .ok_or("physical surfaces cannot be projected into this frame")?;
        client.set_surface_events(surface_events.clone())?;
        let (mut passes, mut fetched, mut coarsened) = (0_usize, 0_usize, 0_usize);
        let summary = loop {
            if passes > newvolim_residency::MAX_ITERATIONS + 8 {
                return Err("the residency loop did not converge".into());
            }
            let dispatch = client.dispatch()?;
            let (output, requests) = dispatch_on_gpu(&dispatch).await?;
            if !self.workspace_requests.accepts(&identity) {
                return Err("browser volume owner was superseded".into());
            }
            passes += 1;
            match client.absorb_requests(&requests)? {
                StepOutcome::Complete => {
                    let pixels = width as usize * height as usize;
                    let rgba: Vec<u8> = output
                        .iter()
                        .take(pixels)
                        .flat_map(|word| word.to_le_bytes())
                        .collect();
                    let depths: Vec<f32> = output
                        .get(pixels..pixels * 2)
                        .ok_or("scene output has no paired depth")?
                        .iter()
                        .map(|bits| f32::from_bits(*bits))
                        .collect();
                    let hits = depths.iter().filter(|depth| depth.is_finite()).count();
                    let plan = client.plan().clone();
                    let drawn = self
                        .composite_browser_overlays(
                            origin,
                            dataset,
                            canvas,
                            width,
                            height,
                            camera,
                            focus_xyz,
                            &plan,
                            rgba,
                            depths,
                            Some(overlay_primitives),
                            lifecycle_token,
                            expected_key.clone(),
                            &identity,
                        )
                        .await?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                    let cache = client.cache();
                    break format!(
                        "Browser residency: levels {:?}, {passes} passes, {fetched} chunks fetched{}, {hits} of {pixels} pixels hit; cache {} chunks, {} MiB{drawn}",
                        client.plan().levels,
                        if coarsened > 0 {
                            format!(", coarsened {coarsened}×")
                        } else {
                            String::new()
                        },
                        cache.len(),
                        cache.total_words() * 4 / (1024 * 1024)
                    );
                }
                StepOutcome::Planned => {
                    let missing = client.missing_chunks();
                    fetched += missing.len();
                    self.shell.status(format!(
                        "Browser residency: pass {passes}, fetching {} chunks…",
                        missing.len()
                    ));
                    fetch_chunks(
                        origin,
                        dataset,
                        &mut client,
                        &missing,
                        lifecycle_token.0,
                        self.render_client,
                        self.render_stream,
                        &identity.owner_token,
                    )
                    .await?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                }
                StepOutcome::ExceedsPortableBound { required_pages } => {
                    let plan = client.plan();
                    let level_counts = plan
                        .level_counts
                        .iter()
                        .copied()
                        .map(|count| {
                            usize::try_from(count)
                                .map_err(|_| "scene level count exceeds this browser target")
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let coarser = newvolim_residency::coarser_levels(&plan.levels, &level_counts)
                        .ok_or_else(|| {
                        format!(
                            "the coarsest levels {:?} still need {required_pages} pages",
                            plan.levels
                        )
                    })?;
                    let (target, body) = SceneRequestBuilder::plan(
                        origin,
                        dataset,
                        width,
                        height,
                        camera.zoom,
                        camera.orientation,
                        focus_xyz,
                        &self.excluded_channels,
                        &self.isosurfaces,
                        Some(&coarser),
                        &image_recipe,
                        &authorities,
                        self.timepoint,
                    )?;
                    let plan: ScenePlan = post_route(&target, &body)
                        .await
                        .map_err(BrowserRenderFailure::from_route)?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                    ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
                    client = ClientResidency::new(plan, &ray_words, client.into_cache())?;
                    client.set_surface_events(surface_events.clone())?;
                    coarsened += 1;
                }
            }
        };
        Ok(summary)
    }

    /// Finish a browser frame: draw 3D detection markers over the intensity result, ordered
    /// against each other in their own depth buffer, then composite vector annotations and
    /// present. Returns a status suffix naming the marker counts.
    #[allow(clippy::too_many_arguments)]
    async fn composite_browser_overlays(
        &self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        plan: &newvolim_residency::ScenePlan,
        mut rgba: Vec<u8>,
        depths: Vec<f32>,
        annotation_primitives: Option<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>>,
        lifecycle_token: RequestToken,
        expected_key: VolumePresentationKey,
        identity: &WorkspaceRequestIdentity,
    ) -> Result<String, String> {
        let image_recipe = TileDisplayRecipe::from_layers(&self.layers, &HashMap::new());
        if let Some(markers) = &self.instance_markers {
            let projection = newvolim_residency::points::ProjectionCamera::from(&plan.camera);
            newvolim_residency::points::overlay_marker_set_with_volume_depth(
                &mut rgba,
                &depths,
                width,
                height,
                &projection,
                markers,
            )?;
        }
        let overlays = self.object_overlays.clone();
        let selected_labels = self.selected_labels.clone();
        let mut status = String::new();
        if overlays.is_empty() && selected_labels.is_empty() {
            self.measurements
                .apply(MeasurementCommand::ObjectMarkerStatsUpdated(None));
        } else {
            let presentation_revision = self.presentation_revision;
            let marker_key = ObjectMarkerCacheKey {
                tab: self.tab.clone(),
                overlays: overlays.clone(),
                selected_labels: selected_labels.clone(),
                budget: newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
                presentation_revision,
            };
            let marker_target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ObjectsMarkers3d,
            >(
                origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.to_owned(),
                },
                &newvolim_protocol::ObjectMarkersQuery {
                    render: Some("markers-v6".into()),
                    overlays: newvolim_protocol::QueryValueV1(overlays.clone()),
                    labels: (!selected_labels.is_empty())
                        .then(|| newvolim_protocol::QueryValueV1(selected_labels.clone())),
                    budget: Some(newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET),
                    v: Some(presentation_revision),
                },
            )?;
            let cached = self
                .measurements
                .object_marker_cache()
                .filter(|(key, _)| *key == marker_key)
                .map(|(_, set)| set);
            let markers = match cached {
                Some(markers) => markers,
                None => {
                    let bytes = get_route_bytes(&marker_target)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !self.workspace_requests.accepts(identity) {
                        return Err("browser overlay owner was superseded".into());
                    }
                    let markers =
                        std::sync::Arc::new(newvolim_residency::points::MarkerSet::decode(&bytes)?);
                    self.measurements
                        .apply(MeasurementCommand::ObjectMarkerCacheUpdated(Some((
                            marker_key,
                            markers.clone(),
                        ))));
                    markers
                }
            };
            let projection = newvolim_residency::points::ProjectionCamera::from(&plan.camera);
            let started = js_sys::Date::now();
            newvolim_residency::points::overlay_marker_set_with_volume_depth(
                &mut rgba,
                &depths,
                width,
                height,
                &projection,
                &markers,
            )?;
            let (shown, total) = (markers.shown(), markers.total());
            self.measurements
                .apply(MeasurementCommand::ObjectMarkerStatsUpdated(Some((
                    shown, total,
                ))));
            let masks = markers.masks.len();
            let contents = match (masks, total) {
                (0, _) => format!(
                    "{shown} markers{}",
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
                (_, 0) => format!("{masks} label volume{}", if masks == 1 { "" } else { "s" }),
                _ => format!(
                    "{masks} label volume{} · {shown} markers{}",
                    if masks == 1 { "" } else { "s" },
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
            };
            status = format!("; {contents} in {:.0} ms", js_sys::Date::now() - started);
        }
        // Physical imported surfaces are independent of QuPath layers, so request their
        // shared projection even when the browser has no editable ROI annotations.
        {
            let primitives = match annotation_primitives {
                Some(primitives) => primitives,
                None => {
                    let target = SceneRequestBuilder::annotation_projection(
                        origin,
                        dataset,
                        width,
                        height,
                        camera.zoom,
                        camera.orientation,
                        focus_xyz,
                        &image_recipe,
                        &self.scene_layers,
                    )?;
                    let words: Vec<u32> = get_route(&target)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !self.workspace_requests.accepts(identity) {
                        return Err("browser overlay owner was superseded".into());
                    }
                    projected_annotations_from_words(&words)?
                }
            };
            if !primitives.is_empty() {
                let frame =
                    palace_core::gpu::PortableFrameAttachments::new(width, height, rgba, depths)
                        .ok_or("scene colour and depth cannot form annotation attachments")?;
                rgba = palace_core::gpu::PortableAnnotationCompositeInput::new(frame, primitives)
                    .ok_or("annotation projection exceeds compositor capacity")?
                    .composite_cpu()
                    .ok_or("annotation compositor rejected the frame")?
                    .rgba;
            }
        }
        if (self.current_key)() != expected_key
            || !self
                .render
                .transport()
                .lifecycle()
                .accepts(lifecycle_token, &expected_key)
        {
            return Ok("Discarded a superseded image/camera recipe".into());
        }
        if !self.workspace_requests.accepts(identity) {
            return Err("browser overlay owner was superseded".into());
        }
        scene_webgpu_present(
            canvas,
            js_sys::Uint8ClampedArray::from(&rgba[..]),
            width,
            height,
        )
        .await
        .map_err(js_error)?;
        Ok(status)
    }
}
