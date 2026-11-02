//! Chunked upload and conversion submission, independent of presentation state.

use crate::app::core::browser_error::js_error;
use crate::app::services::http_client::{post_route, put_route_binary};
use leptos::prelude::*;
use newvolim_protocol::UploadInputRef;
use newvolim_protocol::{
    JobDefinitionSummary, JobInputSelection, JobOutputTarget, RequestedJobResources,
    RequestedOutputPlacement, UploadCreateRequest, UploadFileSpec, UploadSessionSummary,
};

#[derive(Clone, Copy)]
pub(in crate::app) struct UploadSubmissionCoordinator {
    definitions: ReadSignal<Vec<JobDefinitionSummary>>,
}

impl UploadSubmissionCoordinator {
    pub(in crate::app) fn new(definitions: ReadSignal<Vec<JobDefinitionSummary>>) -> Self {
        Self { definitions }
    }

    pub(in crate::app) async fn submit_conversion(
        self,
        origin: String,
        file: web_sys::File,
        output: JobOutputTarget,
        progress: RwSignal<String>,
        batch_index: usize,
        batch_total: usize,
    ) -> Result<newvolim_protocol::JobId, String> {
        let empty = newvolim_protocol::NoParameters {};
        let request = UploadCreateRequest {
            files: vec![UploadFileSpec {
                name: file.name(),
                size: file.size() as u64,
            }],
        };
        let create = crate::api::core::route_target::<
            newvolim_api_contracts::endpoints::UploadsCreate,
        >(&origin, &empty, &empty)?;
        let upload: UploadSessionSummary = post_route(&create, &request)
            .await
            .map_err(|error| error.to_string())?;
        let total_bytes = (file.size() as u64).max(1);
        let mut offset = 0_u64;
        while offset < file.size() as u64 {
            let end = (offset + upload.chunk_size as u64).min(file.size() as u64);
            let blob = file
                .slice_with_f64_and_f64(offset as f64, end as f64)
                .map_err(js_error)?;
            let buffer = wasm_bindgen_futures::JsFuture::from(blob.array_buffer())
                .await
                .map_err(js_error)?;
            let target =
                crate::api::core::route_target::<newvolim_api_contracts::endpoints::UploadsAppend>(
                    &origin,
                    &newvolim_api_contracts::endpoints::UploadChunkPath {
                        id: upload.id.clone(),
                        index: 0,
                    },
                    &newvolim_api_contracts::endpoints::UploadOffsetQuery { offset },
                )?;
            let _: UploadSessionSummary =
                put_route_binary(&target, js_sys::Uint8Array::new(&buffer).to_vec())
                    .await
                    .map_err(|error| error.to_string())?;
            offset = end;
            progress.set(format!(
                "Image {batch_index}/{batch_total}: uploading {} · {:.1}%",
                file.name(),
                100.0 * offset as f64 / total_bytes as f64
            ));
        }
        let complete =
            crate::api::core::route_target::<newvolim_api_contracts::endpoints::UploadsComplete>(
                &origin,
                &newvolim_api_contracts::endpoints::UploadPath {
                    id: upload.id.clone(),
                },
                &empty,
            )?;
        let _: UploadSessionSummary = post_route(&complete, &())
            .await
            .map_err(|error| error.to_string())?;

        let definition = self
            .definitions
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == "image.convert-omezarr")
            .ok_or("OME-Zarr conversion job definition is unavailable")?;
        let payload = newvolim_protocol::ConvertOmeZarrJobPayload {
            upload_id: upload.id.clone(),
            input_file: file.name(),
            series: Vec::new(),
            chunk_zyx: [32, 64, 64],
            target_min_size: 256,
            compression: newvolim_protocol::ConversionCompression::Zstd,
            compression_level: 3,
            downsampling: newvolim_protocol::ConversionDownsampling::Average,
        };
        let output = match output {
            JobOutputTarget::SeparateDataset {
                configured_root_id,
                relative_name,
                conflict_policy,
            } => RequestedOutputPlacement::ConfiguredRoot {
                root_id: newvolim_protocol::OutputRootId(configured_root_id),
                relative_name_template: relative_name,
                conflict_policy,
            },
            _ => return Err("conversion requires a configured output dataset".into()),
        };
        progress.set(format!(
            "Image {batch_index}/{batch_total}: upload complete · submitting conversion…"
        ));
        let request = newvolim_protocol::JobBatchSubmission {
            definition_id: newvolim_protocol::JobDefinitionId(definition.id),
            definition_version: newvolim_protocol::JobDefinitionVersion(definition.version),
            launch_draft_id: None,
            launch_draft_revision: None,
            inputs: JobInputSelection::Uploads {
                uploads: vec![UploadInputRef {
                    upload_id: newvolim_protocol::UploadId(upload.id),
                    expected_version: 1,
                    file_name: file.name(),
                    ordinal: 0,
                }],
            },
            payload: serde_json::to_value(payload).map_err(|error| error.to_string())?,
            output,
            resources: RequestedJobResources {
                profile_id: definition.profile.profile_id,
                maximum_memory_per_node: Some(definition.profile.maximum_memory_per_node),
            },
        };
        let submit = crate::api::core::route_target::<
            newvolim_api_contracts::endpoints::SubmitJobBatch,
        >(&origin, &empty, &empty)?;
        let submitted: newvolim_protocol::JobBatchSubmissionResult = post_route(&submit, &request)
            .await
            .map_err(|error| error.to_string())?;
        submitted
            .jobs
            .into_iter()
            .next()
            .map(|child| child.job_id)
            .ok_or_else(|| "conversion submission returned no child job".into())
    }
}
