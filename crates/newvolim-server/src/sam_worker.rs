//! Bounded, model-owning SAM worker. Candle stays behind Blockflow's plain Rust adapter.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

use blockflow::sam::{
    apply_binary_mask_strokes, rasterize_mask_strokes, BoxPrompt, CachedPredictor, MaskRasterShape,
    PointPrompt, PromptSet, Sam1CachedPredictor, Sam2Variant, VideoPredictor, VideoRgbFrame,
    VideoSession,
};
use newvolim_protocol::{
    SamMaskCandidate, SamMaskMode, SamMaskShape, SamPreviewResponse, SamPromptSet,
    SamPropagationCorrection, SamPropagationDirection, SamPropagationRequest, SamPropagationState,
    SamPropagationStatus, SamRleMask,
};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::versioned_document::next_durable_revision;

const MAX_PROPAGATIONS: usize = 4;
const MAX_PROPAGATION_SLICES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SamPropagationErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct SamPropagationError {
    kind: SamPropagationErrorKind,
    message: String,
}

impl SamPropagationError {
    fn new(kind: SamPropagationErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::new(SamPropagationErrorKind::Conflict, message)
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self::new(SamPropagationErrorKind::Unavailable, message)
    }

    pub(crate) fn kind(&self) -> SamPropagationErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<String> for SamPropagationError {
    fn from(message: String) -> Self {
        Self::new(SamPropagationErrorKind::Invalid, message)
    }
}

pub struct SamImage {
    pub key: String,
    pub rgb: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub crop_origin: [f64; 2],
    pub crop_extent: [f64; 2],
}

enum Work {
    Preview {
        image: SamImage,
        prompts: SamPromptSet,
        mask_input: Option<Vec<f32>>,
        recipe_revision: u64,
        reply: oneshot::Sender<Result<SamPreviewResponse, String>>,
    },
    Propagate {
        id: String,
        images: Vec<SamImage>,
        request: SamPropagationRequest,
    },
    Correct {
        id: String,
        correction: SamPropagationCorrection,
        reply: oneshot::Sender<Result<SamPropagationStatus, String>>,
    },
}

struct PropagationData {
    status: SamPropagationStatus,
    masks: HashMap<u32, SamRleMask>,
    image_recipe_revision: u64,
}

struct PropagationRecord {
    owner: String,
    data: Mutex<PropagationData>,
    cancel: AtomicBool,
}

struct VideoEntry {
    session: VideoSession,
    crop_origin: [f64; 2],
    crop_extent: [f64; 2],
    width: usize,
    height: usize,
    z_start: u32,
    z_end: u32,
    object_id: u32,
}

#[derive(Clone)]
pub struct SamWorker {
    sender: mpsc::SyncSender<Work>,
    propagations: Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
}

enum SamModelFiles {
    Full {
        variant: Sam2Variant,
        checkpoint: PathBuf,
    },
    MaskDecoderOverlay {
        variant: Sam2Variant,
        parent: PathBuf,
        decoder: PathBuf,
    },
    Sam1VitB(PathBuf),
    Sam1MaskDecoderOverlay {
        parent: PathBuf,
        decoder: PathBuf,
    },
}

enum StillPredictor {
    Sam2(Sam2Variant, Result<CachedPredictor, String>),
    Sam1(Result<Sam1CachedPredictor, String>),
}

impl SamWorker {
    pub fn start(checkpoint: PathBuf) -> Self {
        Self::start_variant(Sam2Variant::HieraTiny, checkpoint)
    }

    pub fn start_variant(variant: Sam2Variant, checkpoint: PathBuf) -> Self {
        Self::start_files(SamModelFiles::Full {
            variant,
            checkpoint,
        })
    }

    pub fn start_variant_with_mask_decoder(
        variant: Sam2Variant,
        parent: PathBuf,
        decoder: PathBuf,
    ) -> Self {
        Self::start_files(SamModelFiles::MaskDecoderOverlay {
            variant,
            parent,
            decoder,
        })
    }

    pub fn start_sam1_vit_b(checkpoint: PathBuf) -> Self {
        Self::start_files(SamModelFiles::Sam1VitB(checkpoint))
    }

    pub fn start_sam1_vit_b_with_mask_decoder(parent: PathBuf, decoder: PathBuf) -> Self {
        Self::start_files(SamModelFiles::Sam1MaskDecoderOverlay { parent, decoder })
    }

    fn start_files(files: SamModelFiles) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<Work>(2);
        let propagations = Arc::new(Mutex::new(HashMap::new()));
        let worker_propagations = Arc::clone(&propagations);
        thread::Builder::new()
            .name("rozt-sam2".into())
            .spawn(move || run(receiver, files, worker_propagations))
            .expect("spawn SAM worker");
        Self {
            sender,
            propagations,
        }
    }

    pub async fn preview(
        &self,
        image: SamImage,
        prompts: SamPromptSet,
        mask_input: Option<Vec<f32>>,
        recipe_revision: u64,
    ) -> Result<SamPreviewResponse, String> {
        let (reply, receive) = oneshot::channel();
        self.sender
            .try_send(Work::Preview {
                image,
                prompts,
                mask_input,
                recipe_revision,
                reply,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "SAM is busy; retry the newest prompt".to_owned(),
                mpsc::TrySendError::Disconnected(_) => "SAM worker stopped".to_owned(),
            })?;
        receive.await.map_err(|_| "SAM worker stopped".to_owned())?
    }

    pub fn start_propagation(
        &self,
        dataset: String,
        owner: String,
        images: Vec<SamImage>,
        request: SamPropagationRequest,
    ) -> Result<SamPropagationStatus, SamPropagationError> {
        let count = request
            .z_end
            .checked_sub(request.z_start)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| "SAM z range is invalid".to_owned())? as usize;
        if count == 0 || count > MAX_PROPAGATION_SLICES || images.len() != count {
            return Err(format!(
                "SAM propagation requires 1..={MAX_PROPAGATION_SLICES} prepared z slices"
            )
            .into());
        }
        if request.prompts.z < request.z_start || request.prompts.z > request.z_end {
            return Err("SAM seed z is outside the propagation range"
                .to_owned()
                .into());
        }
        let id = Uuid::new_v4().to_string();
        let status = SamPropagationStatus {
            id: id.clone(),
            dataset,
            revision: 1,
            prompt_revision: request.prompts.revision,
            seed_z: request.prompts.z,
            z_start: request.z_start,
            z_end: request.z_end,
            direction: request.direction,
            state: SamPropagationState::Queued,
            completed: 0,
            total: count as u32,
            available_z: Vec::new(),
            error: None,
        };
        let record = Arc::new(PropagationRecord {
            owner,
            data: Mutex::new(PropagationData {
                status: status.clone(),
                masks: HashMap::new(),
                image_recipe_revision: request.image_recipe_revision,
            }),
            cancel: AtomicBool::new(false),
        });
        {
            let mut propagations = self
                .propagations
                .lock()
                .map_err(|_| "SAM propagation store is unavailable".to_owned())?;
            while propagations.len() >= MAX_PROPAGATIONS {
                let removable = propagations.iter().find_map(|(id, entry)| {
                    entry
                        .data
                        .lock()
                        .ok()
                        .filter(|data| data.status.state.terminal())
                        .map(|_| id.clone())
                });
                let Some(removable) = removable else {
                    return Err(SamPropagationError::unavailable(
                        "too many active SAM propagation sessions",
                    ));
                };
                propagations.remove(&removable);
            }
            propagations.insert(id.clone(), Arc::clone(&record));
        }
        if let Err(error) = self.sender.try_send(Work::Propagate {
            id: id.clone(),
            images,
            request,
        }) {
            if let Ok(mut propagations) = self.propagations.lock() {
                propagations.remove(&id);
            }
            return Err(SamPropagationError::unavailable(match error {
                mpsc::TrySendError::Full(_) => "SAM is busy; retry propagation",
                mpsc::TrySendError::Disconnected(_) => "SAM worker stopped",
            }));
        }
        Ok(status)
    }

    pub fn propagation_status(
        &self,
        id: &str,
        owner: &str,
    ) -> Result<SamPropagationStatus, SamPropagationError> {
        let record = self.propagation(id, owner)?;
        let status = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?
            .status
            .clone();
        Ok(status)
    }

    pub fn propagation_preview(
        &self,
        id: &str,
        owner: &str,
        z: u32,
    ) -> Result<SamPreviewResponse, SamPropagationError> {
        let record = self.propagation(id, owner)?;
        let data = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
        let mask =
            data.masks.get(&z).cloned().ok_or_else(|| {
                SamPropagationError::conflict("SAM propagation slice is not ready")
            })?;
        Ok(SamPreviewResponse {
            prompt_revision: data.status.prompt_revision,
            image_recipe_revision: data.image_recipe_revision,
            candidates: vec![SamMaskCandidate {
                candidate: 0,
                score: 1.0,
                mask: Some(mask),
                boundary: Vec::new(),
            }],
            selected_candidate: 0,
            predictor: "blockflow-sam2.1-video".into(),
        })
    }

    pub async fn correct_propagation(
        &self,
        id: String,
        owner: String,
        correction: SamPropagationCorrection,
    ) -> Result<SamPropagationStatus, SamPropagationError> {
        let record = self.propagation(&id, &owner)?;
        {
            let data = record
                .data
                .lock()
                .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
            if data.status.revision != correction.expected_revision {
                return Err(SamPropagationError::conflict(format!(
                    "stale SAM propagation revision; current revision is {}",
                    data.status.revision
                )));
            }
            if data.status.state != SamPropagationState::Ready {
                return Err(SamPropagationError::conflict(
                    "SAM propagation is not ready for correction",
                ));
            }
        }
        record.cancel.store(false, Ordering::Release);
        let (reply, receive) = oneshot::channel();
        self.sender
            .try_send(Work::Correct {
                id,
                correction,
                reply,
            })
            .map_err(|error| {
                SamPropagationError::unavailable(match error {
                    mpsc::TrySendError::Full(_) => "SAM is busy; retry the correction",
                    mpsc::TrySendError::Disconnected(_) => "SAM worker stopped",
                })
            })?;
        receive
            .await
            .map_err(|_| SamPropagationError::unavailable("SAM worker stopped"))?
            .map_err(SamPropagationError::from)
    }

    pub fn cancel_propagation(
        &self,
        id: &str,
        owner: &str,
    ) -> Result<SamPropagationStatus, SamPropagationError> {
        let record = self.propagation(id, owner)?;
        let mut data = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
        if data.status.state == SamPropagationState::Publishing {
            return Err(SamPropagationError::conflict(
                "SAM propagation publication is already committing",
            ));
        }
        record.cancel.store(true, Ordering::Release);
        if !data.status.state.terminal() {
            data.status.state = SamPropagationState::Cancelling;
        }
        Ok(data.status.clone())
    }

    pub fn begin_propagation_commit(
        &self,
        id: &str,
        owner: &str,
        expected_revision: u64,
    ) -> Result<(SamPropagationStatus, Vec<(u32, SamRleMask)>), SamPropagationError> {
        let record = self.propagation(id, owner)?;
        let mut data = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
        if data.status.revision != expected_revision {
            return Err(SamPropagationError::conflict(format!(
                "stale SAM propagation revision; current revision is {}",
                data.status.revision
            )));
        }
        if data.status.state != SamPropagationState::Ready {
            return Err(SamPropagationError::conflict(
                "SAM propagation is not ready for publication",
            ));
        }
        if data.masks.len() != data.status.total as usize {
            return Err("SAM propagation volume is incomplete".to_owned().into());
        }
        data.status.state = SamPropagationState::Publishing;
        let mut masks = data
            .masks
            .iter()
            .map(|(z, mask)| (*z, mask.clone()))
            .collect::<Vec<_>>();
        masks.sort_unstable_by_key(|(z, _)| *z);
        Ok((data.status.clone(), masks))
    }

    pub fn finish_propagation_commit(
        &self,
        id: &str,
        owner: &str,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let record = self
            .propagation(id, owner)
            .map_err(SamPropagationError::into_message)?;
        let mut data = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
        match result {
            Ok(()) => {
                data.status.state = SamPropagationState::Published;
                data.status.error = None;
            }
            Err(message) => {
                data.status.state = SamPropagationState::Ready;
                data.status.error = Some(message);
            }
        }
        Ok(())
    }

    fn propagation(
        &self,
        id: &str,
        owner: &str,
    ) -> Result<Arc<PropagationRecord>, SamPropagationError> {
        let record = self
            .propagations
            .lock()
            .map_err(|_| "SAM propagation store is unavailable".to_owned())?
            .get(id)
            .cloned()
            .ok_or_else(|| {
                SamPropagationError::new(
                    SamPropagationErrorKind::NotFound,
                    "SAM propagation session does not exist",
                )
            })?;
        if record.owner != owner {
            return Err(SamPropagationError::new(
                SamPropagationErrorKind::NotFound,
                "SAM propagation session does not exist",
            ));
        }
        Ok(record)
    }
}

fn run(
    receiver: mpsc::Receiver<Work>,
    files: SamModelFiles,
    propagations: Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
) {
    let (mut predictor, video_checkpoint) = match files {
        SamModelFiles::Full {
            variant,
            checkpoint,
        } => (
            StillPredictor::Sam2(variant, CachedPredictor::load(variant, &checkpoint)),
            Some((variant, checkpoint)),
        ),
        SamModelFiles::MaskDecoderOverlay {
            variant,
            parent,
            decoder,
        } => (
            StillPredictor::Sam2(
                variant,
                CachedPredictor::load_with_mask_decoder(variant, parent, decoder),
            ),
            None,
        ),
        SamModelFiles::Sam1VitB(checkpoint) => (
            StillPredictor::Sam1(Sam1CachedPredictor::load_vit_b(checkpoint)),
            None,
        ),
        SamModelFiles::Sam1MaskDecoderOverlay { parent, decoder } => (
            StillPredictor::Sam1(Sam1CachedPredictor::load_vit_b_with_mask_decoder(
                parent, decoder,
            )),
            None,
        ),
    };
    let mut video_predictor = None::<Result<VideoPredictor, String>>;
    let mut videos = HashMap::<String, VideoEntry>::new();
    let mut image_key = None::<String>;
    while let Ok(work) = receiver.recv() {
        match work {
            Work::Preview {
                image,
                prompts,
                mask_input,
                recipe_revision,
                reply,
            } => {
                let result = predict(
                    &mut predictor,
                    &mut image_key,
                    image,
                    prompts,
                    mask_input,
                    recipe_revision,
                );
                let _ = reply.send(result);
            }
            Work::Propagate {
                id,
                images,
                request,
            } => {
                let result = video_checkpoint
                    .as_ref()
                    .ok_or_else(|| {
                        "this fine-tuned model revision supports 2D prompts, not z propagation"
                            .to_owned()
                    })
                    .and_then(|checkpoint| {
                        start_video(
                            &id,
                            images,
                            request,
                            checkpoint,
                            &mut video_predictor,
                            &mut videos,
                            &propagations,
                        )
                    });
                if let Err(message) = result {
                    fail_propagation(&propagations, &id, message);
                    videos.remove(&id);
                }
            }
            Work::Correct {
                id,
                correction,
                reply,
            } => {
                let result = correct_video(
                    &id,
                    correction,
                    &mut video_predictor,
                    &mut videos,
                    &propagations,
                );
                if let Err(message) = &result {
                    fail_propagation(&propagations, &id, message.clone());
                }
                let _ = reply.send(result);
            }
        }
    }
}

fn predict(
    predictor: &mut StillPredictor,
    image_key: &mut Option<String>,
    image: SamImage,
    prompts: SamPromptSet,
    mask_input: Option<Vec<f32>>,
    recipe_revision: u64,
) -> Result<SamPreviewResponse, String> {
    let prompt_revision = prompts.revision;
    if image_key.as_ref() != Some(&image.key) {
        match predictor {
            StillPredictor::Sam2(_, predictor) => predictor
                .as_mut()
                .map_err(|message| message.clone())?
                .set_image(&image.rgb, image.width, image.height)?,
            StillPredictor::Sam1(predictor) => predictor
                .as_mut()
                .map_err(|message| message.clone())?
                .set_image(&image.rgb, image.width, image.height)?,
        };
        *image_key = Some(image.key.clone());
    }
    let scale = [
        image.width as f32 / image.crop_extent[0].max(1.0) as f32,
        image.height as f32 / image.crop_extent[1].max(1.0) as f32,
    ];
    let points = prompts
        .points
        .iter()
        .map(|point| PointPrompt {
            x: (point.xy[0] - image.crop_origin[0]) as f32 * scale[0],
            y: (point.xy[1] - image.crop_origin[1]) as f32 * scale[1],
            positive: point.positive,
        })
        .collect();
    let bounding_box = prompts.boxes.last().map(|bounds| BoxPrompt {
        x0: (bounds.min_xy[0] - image.crop_origin[0]) as f32 * scale[0],
        y0: (bounds.min_xy[1] - image.crop_origin[1]) as f32 * scale[1],
        x1: (bounds.max_xy[0] - image.crop_origin[0]) as f32 * scale[0],
        y1: (bounds.max_xy[1] - image.crop_origin[1]) as f32 * scale[1],
    });
    let strokes = prompts
        .mask_strokes
        .iter()
        .map(|stroke| {
            (
                match stroke.shape {
                    SamMaskShape::Brush => MaskRasterShape::Brush(stroke.radius_level_zero as f32),
                    SamMaskShape::Polygon => MaskRasterShape::Polygon,
                },
                match stroke.mode {
                    SamMaskMode::Add => Some(true),
                    SamMaskMode::Subtract => Some(false),
                    SamMaskMode::Erase => None,
                },
                stroke
                    .points
                    .iter()
                    .map(|point| {
                        [
                            (point[0] - image.crop_origin[0]) as f32,
                            (point[1] - image.crop_origin[1]) as f32,
                        ]
                    })
                    .collect(),
            )
        })
        .collect::<Vec<_>>();
    let mask_input = mask_input.map(|values| (values, 256, 256)).or_else(|| {
        (!strokes.is_empty()).then(|| {
            (
                rasterize_mask_strokes(
                    [
                        image.crop_extent[0].ceil() as usize,
                        image.crop_extent[1].ceil() as usize,
                    ],
                    &strokes,
                ),
                256,
                256,
            )
        })
    });
    let prompts = PromptSet {
        points,
        bounding_box,
        mask_input,
    };
    let (prediction, predictor_name) = match predictor {
        StillPredictor::Sam2(variant, predictor) => (
            predictor
                .as_ref()
                .map_err(Clone::clone)?
                .predict(&prompts, true)?,
            match variant {
                Sam2Variant::HieraTiny => "blockflow-sam2.1-hiera-tiny",
                Sam2Variant::HieraSmall => "blockflow-sam2.1-hiera-small",
                Sam2Variant::HieraBasePlus => "blockflow-sam2.1-hiera-base-plus",
                Sam2Variant::HieraLarge => "blockflow-sam2.1-hiera-large",
            },
        ),
        StillPredictor::Sam1(predictor) => (
            predictor
                .as_ref()
                .map_err(Clone::clone)?
                .predict(&prompts, true)?,
            "blockflow-sam1-vit-b",
        ),
    };
    let candidates = prediction
        .masks
        .iter()
        .enumerate()
        .map(|(candidate, mask)| SamMaskCandidate {
            candidate: candidate as u32,
            score: prediction
                .scores
                .get(candidate)
                .copied()
                .unwrap_or_default(),
            mask: Some(SamRleMask {
                width: prediction.width as u32,
                height: prediction.height as u32,
                origin_xy: image.crop_origin,
                extent_xy: image.crop_extent,
                runs: binary_runs(mask),
            }),
            // The browser traces the authoritative bit-packed raster. A second approximate hull
            // would increase transfer size and could disagree around holes and concavities.
            boundary: Vec::new(),
        })
        .collect::<Vec<_>>();
    let selected_candidate = candidates
        .iter()
        .max_by(|left, right| left.score.total_cmp(&right.score))
        .map(|candidate| candidate.candidate)
        .unwrap_or(0);
    Ok(SamPreviewResponse {
        prompt_revision,
        image_recipe_revision: recipe_revision,
        candidates,
        selected_candidate,
        predictor: predictor_name.into(),
    })
}

fn start_video(
    id: &str,
    images: Vec<SamImage>,
    request: SamPropagationRequest,
    model: &(Sam2Variant, PathBuf),
    video_predictor: &mut Option<Result<VideoPredictor, String>>,
    videos: &mut HashMap<String, VideoEntry>,
    propagations: &Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
) -> Result<(), String> {
    let record = propagation_record(propagations, id)?;
    set_propagation_state(&record, SamPropagationState::Encoding, None)?;
    if record.cancel.load(Ordering::Acquire) {
        return cancel_propagation_record(&record);
    }
    let first = images
        .first()
        .ok_or_else(|| "SAM propagation has no slices".to_owned())?;
    if images.iter().any(|image| {
        image.width != first.width
            || image.height != first.height
            || image.crop_origin != first.crop_origin
            || image.crop_extent != first.crop_extent
    }) {
        return Err("SAM propagation crops are not spatially aligned".into());
    }
    let predictor = video_predictor
        .get_or_insert_with(|| VideoPredictor::load(model.0, &model.1))
        .as_ref()
        .map_err(Clone::clone)?;
    let frames = images
        .iter()
        .map(|image| VideoRgbFrame {
            rgb: &image.rgb,
            width: image.width,
            height: image.height,
        })
        .collect::<Vec<_>>();
    let mut session = predictor.init(&frames)?;
    if record.cancel.load(Ordering::Acquire) {
        return cancel_propagation_record(&record);
    }
    let seed_index = (request.prompts.z - request.z_start) as usize;
    let (points, bounding_box) = video_prompts(&request.prompts, first);
    let seed = predictor.correct_points_or_box(
        &mut session,
        seed_index,
        request.object_id,
        &points,
        bounding_box,
        true,
    )?;
    store_video_mask(&record, request.prompts.z, request.object_id, first, seed)?;
    set_propagation_state(&record, SamPropagationState::Propagating, None)?;
    propagate_order(
        predictor,
        &mut session,
        &record,
        request.z_start,
        request.z_end,
        request.prompts.z,
        request.direction,
        request.object_id,
        first,
    )?;
    if record.cancel.load(Ordering::Acquire) {
        return cancel_propagation_record(&record);
    }
    set_propagation_state(&record, SamPropagationState::Ready, None)?;
    videos.insert(
        id.to_owned(),
        VideoEntry {
            session,
            crop_origin: first.crop_origin,
            crop_extent: first.crop_extent,
            width: first.width,
            height: first.height,
            z_start: request.z_start,
            z_end: request.z_end,
            object_id: request.object_id,
        },
    );
    Ok(())
}

fn correct_video(
    id: &str,
    correction: SamPropagationCorrection,
    video_predictor: &mut Option<Result<VideoPredictor, String>>,
    videos: &mut HashMap<String, VideoEntry>,
    propagations: &Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
) -> Result<SamPropagationStatus, String> {
    let record = propagation_record(propagations, id)?;
    let predictor = video_predictor
        .as_ref()
        .ok_or_else(|| "SAM video predictor is not loaded".to_owned())?
        .as_ref()
        .map_err(Clone::clone)?;
    let video = videos
        .get_mut(id)
        .ok_or_else(|| "SAM propagation session is no longer resident".to_owned())?;
    if correction.prompts.z < video.z_start || correction.prompts.z > video.z_end {
        return Err("SAM correction z is outside the propagation range".into());
    }
    let image = SamImage {
        key: String::new(),
        rgb: Vec::new(),
        width: video.width,
        height: video.height,
        crop_origin: video.crop_origin,
        crop_extent: video.crop_extent,
    };
    let (points, bounding_box) = video_prompts(&correction.prompts, &image);
    let frame_index = (correction.prompts.z - video.z_start) as usize;
    {
        let mut data = record
            .data
            .lock()
            .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
        if data.status.revision != correction.expected_revision {
            return Err(format!(
                "stale SAM propagation revision; current revision is {}",
                data.status.revision
            ));
        }
        data.status.revision =
            next_durable_revision(data.status.revision).map_err(|error| error.to_string())?;
        data.status.prompt_revision = correction.prompts.revision;
        data.status.direction = correction.direction;
        data.status.state = SamPropagationState::Propagating;
        data.status.completed = 0;
        data.status.error = None;
    }
    let mut corrected = None;
    if !correction.prompts.mask_strokes.is_empty() {
        let current = {
            let data = record
                .data
                .lock()
                .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
            data.masks
                .get(&correction.prompts.z)
                .cloned()
                .ok_or_else(|| "SAM correction slice is not available".to_owned())?
        };
        let base = decode_binary_runs(&current)?;
        let strokes = correction
            .prompts
            .mask_strokes
            .iter()
            .map(|stroke| {
                (
                    match stroke.shape {
                        SamMaskShape::Brush => {
                            MaskRasterShape::Brush(stroke.radius_level_zero as f32)
                        }
                        SamMaskShape::Polygon => MaskRasterShape::Polygon,
                    },
                    match stroke.mode {
                        SamMaskMode::Add => Some(true),
                        SamMaskMode::Subtract => Some(false),
                        SamMaskMode::Erase => None,
                    },
                    stroke
                        .points
                        .iter()
                        .map(|point| {
                            [
                                (point[0] - video.crop_origin[0]) as f32,
                                (point[1] - video.crop_origin[1]) as f32,
                            ]
                        })
                        .collect(),
                )
            })
            .collect::<Vec<_>>();
        let drawn = apply_binary_mask_strokes(
            &base,
            [video.width, video.height],
            [
                video.crop_extent[0].ceil().max(1.0) as usize,
                video.crop_extent[1].ceil().max(1.0) as usize,
            ],
            &strokes,
        )?;
        corrected = Some(predictor.correct_mask(
            &mut video.session,
            frame_index,
            video.object_id,
            &drawn,
            video.width,
            video.height,
        )?);
    }
    if !points.is_empty() || bounding_box.is_some() {
        corrected = Some(predictor.correct_points_or_box(
            &mut video.session,
            frame_index,
            video.object_id,
            &points,
            bounding_box,
            false,
        )?);
    }
    let corrected = corrected.ok_or_else(|| "SAM correction contains no prompts".to_owned())?;
    store_video_mask(
        &record,
        correction.prompts.z,
        video.object_id,
        &image,
        corrected,
    )?;
    propagate_order(
        predictor,
        &mut video.session,
        &record,
        video.z_start,
        video.z_end,
        correction.prompts.z,
        correction.direction,
        video.object_id,
        &image,
    )?;
    if record.cancel.load(Ordering::Acquire) {
        cancel_propagation_record(&record)?;
    } else {
        set_propagation_state(&record, SamPropagationState::Ready, None)?;
    }
    let status = record
        .data
        .lock()
        .map_err(|_| "SAM propagation status is unavailable".to_owned())?
        .status
        .clone();
    Ok(status)
}

#[allow(clippy::too_many_arguments)]
fn propagate_order(
    predictor: &VideoPredictor,
    session: &mut VideoSession,
    record: &PropagationRecord,
    z_start: u32,
    z_end: u32,
    seed_z: u32,
    direction: SamPropagationDirection,
    object_id: u32,
    image: &SamImage,
) -> Result<(), String> {
    let forward = matches!(
        direction,
        SamPropagationDirection::Forward | SamPropagationDirection::Both
    );
    let reverse = matches!(
        direction,
        SamPropagationDirection::Reverse | SamPropagationDirection::Both
    );
    if forward {
        for z in seed_z.saturating_add(1)..=z_end {
            if record.cancel.load(Ordering::Acquire) {
                return cancel_propagation_record(record);
            }
            let output = predictor.propagate_frame(session, (z - z_start) as usize, false)?;
            store_video_mask(record, z, object_id, image, output)?;
        }
    }
    if reverse {
        for z in (z_start..seed_z).rev() {
            if record.cancel.load(Ordering::Acquire) {
                return cancel_propagation_record(record);
            }
            let output = predictor.propagate_frame(session, (z - z_start) as usize, true)?;
            store_video_mask(record, z, object_id, image, output)?;
        }
    }
    Ok(())
}

fn video_prompts(
    prompts: &SamPromptSet,
    image: &SamImage,
) -> (Vec<PointPrompt>, Option<BoxPrompt>) {
    let scale = [
        image.width as f32 / image.crop_extent[0].max(1.0) as f32,
        image.height as f32 / image.crop_extent[1].max(1.0) as f32,
    ];
    let points = prompts
        .points
        .iter()
        .map(|point| PointPrompt {
            x: (point.xy[0] - image.crop_origin[0]) as f32 * scale[0],
            y: (point.xy[1] - image.crop_origin[1]) as f32 * scale[1],
            positive: point.positive,
        })
        .collect();
    let bounding_box = prompts.boxes.last().map(|bounds| BoxPrompt {
        x0: (bounds.min_xy[0] - image.crop_origin[0]) as f32 * scale[0],
        y0: (bounds.min_xy[1] - image.crop_origin[1]) as f32 * scale[1],
        x1: (bounds.max_xy[0] - image.crop_origin[0]) as f32 * scale[0],
        y1: (bounds.max_xy[1] - image.crop_origin[1]) as f32 * scale[1],
    });
    (points, bounding_box)
}

fn store_video_mask(
    record: &PropagationRecord,
    z: u32,
    object_id: u32,
    image: &SamImage,
    output: blockflow::sam::VideoMaskFrame,
) -> Result<(), String> {
    let position = output
        .object_ids
        .iter()
        .position(|candidate| *candidate == object_id)
        .ok_or_else(|| format!("SAM propagation did not return object {object_id}"))?;
    let mask = output
        .masks
        .get(position)
        .ok_or_else(|| "SAM propagation mask output is incomplete".to_owned())?;
    let mut data = record
        .data
        .lock()
        .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
    data.masks.insert(
        z,
        SamRleMask {
            width: output.width as u32,
            height: output.height as u32,
            origin_xy: image.crop_origin,
            extent_xy: image.crop_extent,
            runs: binary_runs_bool(mask),
        },
    );
    data.status.completed = data
        .status
        .completed
        .saturating_add(1)
        .min(data.status.total);
    if !data.status.available_z.contains(&z) {
        data.status.available_z.push(z);
        data.status.available_z.sort_unstable();
    }
    Ok(())
}

fn propagation_record(
    propagations: &Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
    id: &str,
) -> Result<Arc<PropagationRecord>, String> {
    propagations
        .lock()
        .map_err(|_| "SAM propagation store is unavailable".to_owned())?
        .get(id)
        .cloned()
        .ok_or_else(|| "SAM propagation session does not exist".to_owned())
}

fn set_propagation_state(
    record: &PropagationRecord,
    state: SamPropagationState,
    error: Option<String>,
) -> Result<(), String> {
    let mut data = record
        .data
        .lock()
        .map_err(|_| "SAM propagation status is unavailable".to_owned())?;
    data.status.state = state;
    data.status.error = error;
    Ok(())
}

fn cancel_propagation_record(record: &PropagationRecord) -> Result<(), String> {
    set_propagation_state(record, SamPropagationState::Cancelled, None)
}

fn fail_propagation(
    propagations: &Arc<Mutex<HashMap<String, Arc<PropagationRecord>>>>,
    id: &str,
    message: String,
) {
    if let Ok(record) = propagation_record(propagations, id) {
        let _ = set_propagation_state(&record, SamPropagationState::Failed, Some(message));
    }
}

fn binary_runs(mask: &[f32]) -> Vec<u32> {
    let mut runs = Vec::new();
    let mut foreground = false;
    let mut length = 0_u32;
    for value in mask {
        let next = *value > 0.0;
        if next == foreground && length < u32::MAX {
            length += 1;
        } else {
            runs.push(length);
            foreground = next;
            length = 1;
        }
    }
    runs.push(length);
    runs
}

fn binary_runs_bool(mask: &[bool]) -> Vec<u32> {
    let mut runs = Vec::new();
    let mut foreground = false;
    let mut length = 0_u32;
    for value in mask {
        if *value == foreground && length < u32::MAX {
            length += 1;
        } else {
            runs.push(length);
            foreground = *value;
            length = 1;
        }
    }
    runs.push(length);
    runs
}

fn decode_binary_runs(mask: &SamRleMask) -> Result<Vec<bool>, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM correction mask dimensions overflow".to_owned())?;
    let mut decoded = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let next = decoded
            .len()
            .checked_add(*run as usize)
            .ok_or_else(|| "SAM correction mask runs overflow".to_owned())?;
        if next > pixels {
            return Err("SAM correction mask runs exceed its dimensions".into());
        }
        decoded.resize(next, foreground);
        foreground = !foreground;
    }
    if decoded.len() != pixels {
        return Err("SAM correction mask runs do not fill its dimensions".into());
    }
    Ok(decoded)
}
