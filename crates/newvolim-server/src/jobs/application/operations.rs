//! Job lifecycle and review-preview use cases, independent of HTTP transport.

use newvolim_protocol::{JobLabelPreviewSummary, JobSummary, LabelTileQuery, OrthogonalPlane};

use crate::dataset::imaging::XY_TILE_EDGE;
use crate::jobs::admission::service::resolve_submission;
use crate::jobs::application::context::{JobControlContext, JobPreviewContext, JobRetryContext};
use crate::server_services::{bounded_storage, scoped_blocking};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OperationsErrorKind {
    Invalid,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct OperationsError {
    pub(crate) kind: OperationsErrorKind,
    pub(crate) message: String,
}

impl OperationsError {
    fn new(kind: OperationsErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum JobMutation {
    Cancel,
    Pause,
    Resume,
    ApproveReview,
    RejectReview,
    RetryCleanup,
}

impl JobMutation {
    fn audit_action(self) -> &'static str {
        match self {
            Self::Cancel => "job.cancel",
            Self::Pause => "job.pause",
            Self::Resume => "job.resume",
            Self::ApproveReview => "job.review_approve",
            Self::RejectReview => "job.review_reject",
            Self::RetryCleanup => "job.retry_cleanup",
        }
    }
}

pub(crate) async fn mutate_job(
    state: &JobControlContext,
    actor: String,
    id: String,
    mutation: JobMutation,
) -> Result<JobSummary, OperationsError> {
    let jobs = state.jobs.clone();
    let auth = state.auth.clone();
    let action = mutation.audit_action();
    let subject = id.clone();
    bounded_storage(move || {
        let result = match mutation {
            JobMutation::Cancel => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .cancel(&id)
            }
            JobMutation::Pause => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .pause(&id)
            }
            JobMutation::Resume => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .resume(&id)
            }
            JobMutation::ApproveReview => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .approve_review(&id)
            }
            JobMutation::RejectReview => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .reject_review(&id)
            }
            JobMutation::RetryCleanup => {
                crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
                    .coordinator()
                    .retry_cleanup(&id)
            }
        };
        if result.is_ok() {
            if let Err(message) = auth.audit(&actor, action, &subject) {
                eprintln!("{action} audit failed after commit: {message}");
            }
        }
        result
    })
    .await
    .map_err(|message| OperationsError::new(OperationsErrorKind::Unavailable, message))?
    .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))
}

pub(crate) async fn label_preview_summary(
    state: &JobPreviewContext,
    id: String,
) -> Result<JobLabelPreviewSummary, OperationsError> {
    let (staging, input_dataset) =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .coordinator()
            .review_label_staging(&id)
            .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    let features = state.features.clone();
    let levels = scoped_blocking(move || features.labels().staged_label_levels(&staging))
        .await
        .map_err(|_| {
            OperationsError::new(
                OperationsErrorKind::Internal,
                "job label preview discovery task failed",
            )
        })?
        .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    let shape_xyz = levels.first().copied().ok_or_else(|| {
        OperationsError::new(
            OperationsErrorKind::Invalid,
            "job label preview has no arrays",
        )
    })?;
    Ok(JobLabelPreviewSummary {
        job_id: id,
        input_dataset: newvolim_protocol::DatasetId(input_dataset),
        shape_xyz,
        levels,
    })
}

pub(crate) async fn label_preview_xy_tile(
    state: &JobPreviewContext,
    id: String,
    level: usize,
    tile_x: u32,
    tile_y: u32,
    query: LabelTileQuery,
) -> Result<Vec<u8>, OperationsError> {
    let (staging, _) =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .review_label_staging(&id)
            .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features.labels().staged_label_tile(
            &staging,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
            query.z,
        )
    })
    .await
    .map_err(|_| {
        OperationsError::new(
            OperationsErrorKind::Internal,
            "job label preview tile task failed",
        )
    })?
    .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))
}

pub(crate) async fn label_preview_plane_tile(
    state: &JobPreviewContext,
    id: String,
    plane: OrthogonalPlane,
    level: usize,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    query: LabelTileQuery,
) -> Result<Vec<u8>, OperationsError> {
    let (staging, _) =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .review_label_staging(&id)
            .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features.labels().staged_label_plane_tile(
            &staging,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
        )
    })
    .await
    .map_err(|_| {
        OperationsError::new(
            OperationsErrorKind::Internal,
            "job label preview plane tile task failed",
        )
    })?
    .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))
}

pub(crate) async fn retry_job(
    state: JobRetryContext,
    actor: String,
    id: String,
) -> Result<JobSummary, OperationsError> {
    let (request, _, _legacy_additional_inputs) =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs().clone())
            .coordinator()
            .retry_request(&id)
            .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    let resolved = resolve_submission(state.resolution().clone(), &actor, request)
        .await
        .map_err(|error| {
            OperationsError::new(OperationsErrorKind::Invalid, error.into_message())
        })?;
    let jobs = state.jobs().clone();
    let submitter = actor;
    let retry_id = id;
    let job = bounded_storage(move || {
        crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
            .coordinator()
            .submit(
                resolved.request,
                resolved.input_root,
                resolved.feature_root,
                resolved.additional_input_roots,
                resolved.additional_inputs,
                resolved.movie_annotations,
                submitter,
                Some(retry_id),
            )
    })
    .await
    .map_err(|message| OperationsError::new(OperationsErrorKind::Unavailable, message))?
    .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    if let Err(message) = state.auth().audit(&job.submitter, "job.retry", &job.id) {
        eprintln!("job retry audit failed after commit: {message}");
    }
    Ok(job)
}

pub(crate) async fn clear_job(
    state: &JobControlContext,
    actor: String,
    id: String,
) -> Result<(), OperationsError> {
    let coordinator =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .coordinator();
    let auth = state.auth.clone();
    let completion = bounded_storage(move || {
        coordinator.clear_one(&id, |transaction, details| {
            let detail = details
                .first()
                .ok_or_else(|| "clear transaction has no job".to_owned())?;
            auth.record_job_tombstone(transaction, detail, &actor)
        })
    })
    .await
    .map_err(|message| OperationsError::new(OperationsErrorKind::Unavailable, message))?
    .map_err(|message| OperationsError::new(OperationsErrorKind::Invalid, message))?;
    crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(())
}

pub(crate) async fn clear_completed_jobs(
    state: &JobControlContext,
    actor: String,
) -> Result<Vec<String>, OperationsError> {
    let coordinator =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .coordinator();
    let auth = state.auth.clone();
    let completion = bounded_storage(move || {
        coordinator.clear_completed(|transaction, planned| {
            auth.record_job_tombstones(transaction, planned, &actor)
        })
    })
    .await
    .map_err(|message| OperationsError::new(OperationsErrorKind::Unavailable, message))?
    .map_err(|message: String| OperationsError::new(OperationsErrorKind::Internal, message))?;
    let cleared = completion
        .cleared
        .iter()
        .map(|detail| detail.summary.id.clone())
        .collect();
    crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
        .coordinator()
        .finish_clear_in_background(completion);
    Ok(cleared)
}
