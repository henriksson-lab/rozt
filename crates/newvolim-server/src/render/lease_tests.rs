use std::{sync::Arc, time::Duration};

use newvolim_protocol::{
    DatasetAccess, DatasetId, DatasetVersion, FrameCodec, PinnedDatasetInput, PinnedDatasetLocator,
};

use crate::{
    jobs::admission::leases::DatasetLeaseManager,
    render::{
        encoding::{FrameConvergence, RenderBackendIdentity, RenderedFrame, RenderedFramePayload},
        telemetry::{RenderedFrameTelemetry, RenderedObjectCounts},
    },
};

#[tokio::test]
async fn completed_frame_keeps_validated_source_read_lease_through_transport() {
    let leases = DatasetLeaseManager::default();
    let dataset = DatasetId("render-source".into());
    let held = leases.acquire_reads([dataset.clone()]).await.unwrap();
    let frame = RenderedFrame {
        payload: RenderedFramePayload {
            color: Vec::new(),
            mime_type: "image/webp",
            codec: FrameCodec::LosslessWebp,
            depth: None,
        },
        objects: RenderedObjectCounts::default(),
        telemetry: RenderedFrameTelemetry {
            render_ms: 0.0,
            prepare_ms: 0.0,
            annotation_projection_ms: 0.0,
            native_timings: None,
            portable_gpu_ms: 0.0,
            attachment_ms: 0.0,
            overlay_ms: 0.0,
            encode_ms: 0.0,
            queue_ms: 0.0,
            session_prepare_ms: 0.0,
            cache: Default::default(),
            portable_phases: Default::default(),
        },
        backend: RenderBackendIdentity::PortableDemand,
        convergence: FrameConvergence::Final,
        _source_read_leases: Arc::new(held),
    };
    let writer = [PinnedDatasetInput {
        dataset_id: dataset,
        expected_version: DatasetVersion(1).try_into().unwrap(),
        locator: PinnedDatasetLocator::default(),
        source_revision: "test:1".into(),
        access: DatasetAccess::Write {
            namespaces: vec!["image".into()],
        },
    }];

    assert!(
        tokio::time::timeout(Duration::from_millis(20), leases.acquire(&writer))
            .await
            .is_err()
    );
    drop(frame);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), leases.acquire(&writer))
            .await
            .unwrap()
            .is_ok()
    );
}
