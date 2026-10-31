use super::{
    Arc, CameraControls, Duration, FrameSize, NativeMaskVolume, NativeProjectedMarker,
    PalaceNativeConfig, PalaceNativeRequest, PalaceNativeWorker, Path, PersistentFrameRenderer,
    PersistentRefineResult, PersistentRenderResult, ProgressiveFramePolicy, ScalarTransfer,
    ScalarVolumeSource,
};

/// Sendable handle for a Palace renderer which remains on one dedicated OS thread.
///
/// `palace_core::RunTime` and its operator graphs deliberately contain thread-affine state and
/// are not `Send`. Creating them inside this worker, rather than moving them into a Tokio blocking
/// task, lets Palace retain Vulkan pipelines, feedback state, and CPU/GPU allocations across all
/// server frames.
#[derive(Clone)]
pub(super) struct PalaceNativeService {
    pub(super) worker: Arc<PalaceNativeWorker>,
}

impl PalaceNativeService {
    pub(super) fn start(config: PalaceNativeConfig) -> Result<Self, String> {
        let (requests, receiver) = std::sync::mpsc::channel::<PalaceNativeRequest>();
        let thread = std::thread::Builder::new()
            .name("rozt-palace-vulkan".into())
            .spawn(move || {
                let make_renderer = || -> Result<PersistentFrameRenderer, String> {
                    let mut renderer = PersistentFrameRenderer::with_runtime_config(
                        config.cpu_cache_bytes,
                        config.gpu_cache_bytes,
                        config.cached_datasets,
                        config.devices.clone(),
                    )
                    .map_err(|error| error.to_string())?;
                    renderer
                        .prewarm_native_scalar_pipelines()
                        .map_err(|error| format!("Palace native pipeline prewarm failed: {error}"))?;
                    Ok(renderer)
                };
                let mut renderer = make_renderer();
                while let Ok(request) = receiver.recv() {
                    match request {
                        PalaceNativeRequest::Render {
                            root,
                            size,
                            controls,
                            transfers,
                            annotations,
                            world_annotations,
                            masks,
                            markers,
                            mask_camera,
                            policy,
                            response,
                        } => {
                            let result = match renderer.as_mut() {
                                Ok(renderer) => match transfers.as_slice() {
                                    [(source, transfer)] if !annotations.is_empty() || world_annotations.is_some() || !masks.is_empty() || !markers.is_empty() => renderer
                                        .render_local_zarr_scalar_selection_with_annotations_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, &annotations,
                                            world_annotations.as_ref(), &masks, &markers, mask_camera, policy,
                                        ),
                                    [(source, transfer)] => renderer
                                        .render_local_zarr_scalar_selection_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, policy,
                                        ),
                                    channels @ [_, _, ..] if channels.len() <= 4 => renderer
                                        .render_local_zarr_multi_scalar_selections_versioned_using(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            &annotations,
                                            world_annotations.as_ref(),
                                            &masks,
                                            &markers,
                                            mask_camera,
                                            policy,
                                        ),
                                    [] => renderer
                                        .render_local_zarr_with_camera_attachments_using_versioned(
                                            &root,
                                            size,
                                            controls,
                                            palace_frame::CameraRenderOptions::default(),
                                        ),
                                    _ => Err(palace_frame::FrameError::InvalidTransfer),
                                }
                                .map_err(|error| error.to_string()),
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                renderer = make_renderer();
                            }
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Refine {
                            size,
                            controls,
                            transfers,
                            frame_duration,
                            response,
                        } => {
                            let result = match renderer.as_mut() {
                                Ok(renderer) => match transfers.as_slice() {
                                    [(source, transfer)] => renderer
                                        .refine_local_zarr_scalar_selection_versioned(
                                            &source.root, source.selection.clone(), size, controls, *transfer,
                                            frame_duration,
                                        ),
                                    channels @ [_, _, ..] if channels.len() <= 4 => renderer
                                        .refine_local_zarr_multi_scalar_selections_versioned(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            frame_duration,
                                        ),
                                    _ => Err(palace_frame::FrameError::InvalidTransfer),
                                }
                                .map_err(|error| error.to_string()),
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                renderer = make_renderer();
                            }
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Shutdown => break,
                    }
                }
            })
            .map_err(|error| format!("could not start Palace Vulkan worker: {error}"))?;
        Ok(Self {
            worker: Arc::new(PalaceNativeWorker {
                requests,
                thread: std::sync::Mutex::new(Some(thread)),
            }),
        })
    }

    pub(super) fn render(
        &self,
        root: &Path,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
    ) -> Result<PersistentRenderResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Render {
                root: root.to_path_buf(),
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                masks,
                markers,
                mask_camera,
                policy,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a frame".to_owned())?
    }

    pub(super) fn refine(
        &self,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        frame_duration: Duration,
    ) -> Result<PersistentRefineResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Refine {
                size,
                controls,
                transfers,
                frame_duration,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a refinement".to_owned())?
    }
}
