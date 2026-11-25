//! The demand-driven residency loop, as a client.
//!
//! The server's demand route (`newvolim-portable`) runs one `PortableResidencyLoop` per
//! (layer, channel), dispatches the scene shader, reads the chunks it missed, plans them into
//! the four static pages, reads them from disk and dispatches again until nothing is missing.
//! This crate is that loop with the two host-bound steps taken out: it does not read chunks
//! (it says which it needs, by layer, level, channel and chunk index) and it does not dispatch
//! (it hands out the byte-identical [`SceneDvrDispatch`] the recorder would build). A browser
//! page drives it with HTTP fetches and WebGPU; a native test drives it with the session's own
//! reads and the local adapter and pins the frame against the server's.
//!
//! What persists across frames is the [`ChunkCache`]: chunk words keyed by channel ordinal,
//! level and chunk index, bounded in words, so a camera move at the same level fetches only
//! what came into view.

pub mod points;

pub use newvolim_protocol::{
    PlanChannel, PlanLayer, RayCamera, ScenePlan, SourcePlan, SourcePlanChannel, SourcePlanLayer,
};

mod limits;
pub use limits::{MAX_ITERATIONS, PAGE_TABLE_CAPACITY, PAGE_TABLE_PROBES};

#[cfg(test)]
fn identity_scene_to_source() -> [[f32; 4]; 3] {
    [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]]
}

mod request;
pub use request::{coarser_levels, ChunkRequest, StepOutcome};

mod chunk_cache;
pub use chunk_cache::{ChunkCache, ChunkCacheTelemetry, ChunkFetchClaim, ChunkKey};

mod client;
pub use client::ClientResidency;

mod page_assembly;
pub use page_assembly::assemble_pages;

mod rays;
pub use rays::{ray_words, ray_words_for_plan, rays_from_words, RAY_WORDS};

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{SourceIdentity, Xyz};
    use palace_core::gpu::{
        PortableFeedbackKey, PortableRayInterval, PortableResidencyTag, PortableTransferFunction,
    };

    #[test]
    fn stable_limits_are_canonical_exports() {
        assert_eq!(PAGE_TABLE_CAPACITY, crate::limits::PAGE_TABLE_CAPACITY);
        assert_eq!(PAGE_TABLE_PROBES, crate::limits::PAGE_TABLE_PROBES);
        assert_eq!(MAX_ITERATIONS, crate::limits::MAX_ITERATIONS);
    }

    fn source(dataset: &str, revision: &str, timepoint: u32) -> SourceIdentity {
        SourceIdentity {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(dataset.into()).unwrap(),
            publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                newvolim_protocol::DatasetVersion(1),
            )
            .unwrap(),
            source_revision: revision.into(),
            layer_instance: "primary".into(),
            timepoint,
        }
    }

    fn plan(width: u32, height: u32) -> ScenePlan {
        ScenePlan {
            width,
            height,
            camera: RayCamera {
                origin_zyx: [3.0, 2.0, -1.0],
                forward_zyx: [0.0, 0.0, 1.0],
                right_zyx: [1.0, 0.0, 0.0],
                up_zyx: [0.0, 1.0, 0.0],
                focal_scale: 0.2679492,
                translation_xyz: [0.0; 3],
                minimum: [0.0; 3],
                maximum: [6.0, 4.0, 2.0],
            },
            levels: vec![0],
            level_counts: vec![2],
            step: 0.5,
            opacity_reference: 1.0,
            layers: vec![PlanLayer {
                layer_id: 7,
                source: source("fixture", "rev1", 0),
                scalar_encoding: 0,
                level: 0,
                dimensions_xyz: [6, 4, 2],
                chunk_shape_xyz: [4, 4, 1],
                minimum: [0.0; 3],
                maximum: [6.0, 4.0, 2.0],
                scene_to_source: identity_scene_to_source(),
                channels: vec![PlanChannel {
                    source_index: 1,
                    ordinal: 0,
                    tag: PortableResidencyTag::compose(0, 0).unwrap(),
                    owner_base: 1,
                    transfer_min: 0.0,
                    transfer_max: 100.0,
                    transfer_entries: vec![[0, 0, 0, 0], [255, 255, 255, 255]],
                    render_mode: 0,
                    isosurface_value: 50.0,
                }],
            }],
        }
    }

    fn rays(count: usize) -> Vec<u32> {
        (0..count)
            .flat_map(|_| {
                PortableRayInterval::new([3.0, 2.0, -1.0], [0.0, 0.0, 1.0], 0.0, 4.0)
                    .unwrap()
                    .words()
            })
            .collect()
    }

    #[test]
    fn client_fits_the_plan_step_to_locally_generated_long_rays() {
        let long = PortableRayInterval::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 4_096.0)
            .unwrap()
            .words();
        let mut scene = plan(1, 1);
        scene.step = 0.5;
        let client = ClientResidency::new(scene, &long, ChunkCache::default()).unwrap();
        assert!(client.plan().step > 0.5);
        assert!(
            (4_096.0 / client.plan().step).ceil()
                <= PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32
        );
    }

    #[test]
    fn a_frame_starts_empty_plans_more_on_misses_and_completes_when_nothing_is_missed() {
        let mut client =
            ClientResidency::new(plan(2, 1), &rays(2), ChunkCache::new(1 << 20)).unwrap();
        assert!(
            client.missing_chunks().is_empty(),
            "nothing is planned before the first dispatch"
        );
        // The bootstrap dispatch carries a placeholder page and an empty residency map.
        let dispatch = client.dispatch().unwrap();
        assert_eq!(dispatch.pages[0], vec![0]);
        assert_eq!(dispatch.request_capacity, PAGE_TABLE_CAPACITY);
        // The shader missed chunks 0 and 3 (the grid is 2×1×2 chunks).
        let key = |chunk: u32| {
            PortableFeedbackKey::new(chunk, PortableResidencyTag::compose(0, 0).unwrap())
                .unwrap()
                .packed()
        };
        let mut requests = vec![u32::MAX; PAGE_TABLE_CAPACITY];
        requests[5] = key(3);
        requests[9] = key(0);
        requests[11] = key(3);
        assert_eq!(
            client.absorb_requests(&requests).unwrap(),
            StepOutcome::Planned
        );
        let missing = client.missing_chunks();
        assert_eq!(
            missing
                .iter()
                .map(|m| (
                    m.layer_id,
                    m.level,
                    m.source_index,
                    m.ordinal,
                    m.chunk_index,
                    m.chunk_xyz
                ))
                .collect::<Vec<_>>(),
            vec![
                (7, 0, 1, 0, 0, Xyz::new(0, 0, 0)),
                (7, 0, 1, 0, 3, Xyz::new(1, 0, 1)),
            ],
            "planned in ascending chunk order, once each"
        );
        assert!(
            client.dispatch().is_err(),
            "planned chunks must be fetched before dispatching"
        );
        // Chunk 0 is a full 4×4×1 chunk; chunk 3 is the x-edge chunk, 2×4×1.
        client.insert_chunk(&missing[0], (0..16).collect());
        client.insert_chunk(&missing[1], (100..108).collect());
        let dispatch = client.dispatch().unwrap();
        assert_eq!(
            dispatch.pages[0].len(),
            24,
            "both chunks in page 0, back to back"
        );
        assert_eq!(&dispatch.pages[0][..16], &(0..16).collect::<Vec<u32>>()[..]);
        assert_eq!(
            &dispatch.pages[0][16..],
            &(100..108).collect::<Vec<u32>>()[..]
        );
        assert!(dispatch.pages[1].is_empty());
        // Nothing missed: complete. Absorbing the same keys again would be a desynchronization.
        assert_eq!(
            client
                .absorb_requests(&vec![u32::MAX; PAGE_TABLE_CAPACITY])
                .unwrap(),
            StepOutcome::Complete
        );
        let cache = client.into_cache();
        assert_eq!((cache.len(), cache.total_words()), (2, 24));
    }

    #[test]
    fn a_request_for_a_channel_the_frame_lacks_is_an_error_and_a_bound_is_reported() {
        let mut client = ClientResidency::new(plan(1, 1), &rays(1), ChunkCache::default()).unwrap();
        let foreign = PortableFeedbackKey::new(0, PortableResidencyTag::compose(3, 0).unwrap())
            .unwrap()
            .packed();
        assert!(client.absorb_requests(&[foreign]).is_err());
        // A chunk larger than a page cannot be planned: the loop reports the bound.
        let mut huge = plan(1, 1);
        huge.layers[0].dimensions_xyz = [2048, 2048, 1];
        huge.layers[0].chunk_shape_xyz = [2048, 2048, 1];
        let mut client = ClientResidency::new(huge, &rays(1), ChunkCache::default()).unwrap();
        let key = PortableFeedbackKey::new(0, PortableResidencyTag::compose(0, 0).unwrap())
            .unwrap()
            .packed();
        assert!(matches!(
            client.absorb_requests(&[key]).unwrap(),
            StepOutcome::ExceedsPortableBound { required_pages: 4 }
        ));
    }

    #[test]
    fn source_cache_survives_instance_reorder_but_not_source_revision_or_timepoint_change() {
        let cache = ChunkCache::new(64);
        let request = ChunkRequest {
            layer_id: 1,
            source: source("source-A", "rev1", 0),
            level: 0,
            source_index: 2,
            scalar_encoding: 0,
            ordinal: 0,
            chunk_index: 3,
            chunk_xyz: Xyz::new(3, 0, 0),
        };
        cache.preload(&request, vec![17, 29]);
        let mut copy = request.clone();
        copy.layer_id = 12;
        copy.ordinal = 3;
        assert_eq!(cache.get(&copy).as_deref(), Some([17, 29].as_slice()));
        for different in [
            source("source-B", "rev1", 0),
            source("source-A", "rev2", 0),
            source("source-A", "rev1", 1),
        ] {
            copy.source = different;
            assert!(!cache.contains(&copy));
        }
        copy = request.clone();
        copy.source.publication =
            newvolim_protocol::PinnedDatasetVersion::try_from(newvolim_protocol::DatasetVersion(2))
                .unwrap();
        assert!(!cache.contains(&copy));
        copy = request.clone();
        copy.source.layer_instance = "comparison".into();
        assert!(!cache.contains(&copy));
        copy = request.clone();
        copy.source_index += 1;
        assert!(!cache.contains(&copy));
    }

    #[test]
    fn the_cache_evicts_oldest_first_and_rejects_an_oversized_entry() {
        let cache = ChunkCache::new(10);
        let request = |chunk_index: u32| ChunkRequest {
            layer_id: 1,
            source: source("fixture", "rev1", 0),
            level: 0,
            source_index: 0,
            scalar_encoding: 0,
            ordinal: 0,
            chunk_index,
            chunk_xyz: Xyz::from([0; 3]),
        };
        cache.preload(&request(1), vec![0; 4]);
        cache.preload(&request(2), vec![0; 4]);
        cache.preload(&request(3), vec![0; 4]);
        assert!(
            !cache.contains(&request(1))
                && cache.contains(&request(2))
                && cache.contains(&request(3))
        );
        assert_eq!(cache.total_words(), 8);
        cache.preload(&request(4), vec![0; 40]);
        assert!(!cache.contains(&request(4)));
        assert_eq!((cache.len(), cache.total_words()), (0, 0));
        // Re-inserting refreshes, not duplicates.
        let cache = ChunkCache::new(100);
        cache.preload(&request(1), vec![0; 4]);
        cache.preload(&request(1), vec![0; 6]);
        assert_eq!((cache.len(), cache.total_words()), (1, 6));
    }

    #[test]
    fn uniform_chunks_share_one_allocation_and_cost_little_budget() {
        let cache = ChunkCache::new(1_000);
        let request = |chunk_index: u32| ChunkRequest {
            layer_id: 1,
            source: source("fixture", "rev1", 0),
            level: 0,
            source_index: 0,
            scalar_encoding: 0,
            ordinal: 0,
            chunk_index,
            chunk_xyz: Xyz::from([0; 3]),
        };
        for index in 0..10 {
            cache.preload(&request(index), vec![0; 4_096]);
        }
        assert_eq!((cache.len(), cache.total_words()), (10, 640));
        let first = cache.get(&request(0)).unwrap();
        let last = cache.get(&request(9)).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &last));
        assert_eq!(last.len(), 4_096);
        assert!(last.iter().all(|&word| word == 0));
        // Another value or length is its own allocation; a varying chunk is charged in full.
        cache.preload(&request(10), vec![7; 4_096]);
        assert_eq!(cache.get(&request(10)).unwrap()[4_095], 7);
        let mut varying = vec![0; 4_096];
        varying[17] = 1;
        cache.preload(&request(11), varying);
        assert!(
            !cache.contains(&request(11)),
            "4096 varying words exceed the budget"
        );
    }

    #[test]
    fn chunk_fetch_waiters_observe_insert_abandon_and_admission_rejection() {
        futures::executor::block_on(async {
            let cache = ChunkCache::new(16);
            let request = ChunkRequest {
                layer_id: 1,
                source: source("fixture", "rev1", 0),
                level: 0,
                source_index: 0,
                scalar_encoding: 0,
                ordinal: 0,
                chunk_index: 0,
                chunk_xyz: Xyz::from([0; 3]),
            };
            let claim = cache.claim_fetch(&request).expect("first owner");
            let waiting = cache.wait_fetch(&request);
            claim.complete(vec![1]);
            assert_eq!(waiting.await, newvolim_cache::FetchOutcome::Ready);

            let mut oversized = request.clone();
            oversized.chunk_index = 1;
            let bounded = ChunkCache::new(1);
            let claim = bounded.claim_fetch(&oversized).expect("first owner");
            let waiting = bounded.wait_fetch(&oversized);
            claim.complete(vec![1, 2]);
            assert!(matches!(
                waiting.await,
                newvolim_cache::FetchOutcome::Failed(newvolim_cache::FetchFailure {
                    kind: newvolim_cache::FetchFailureKind::NotAdmitted,
                    ..
                })
            ));
            assert!(!bounded.contains(&oversized));

            let mut abandoned = request.clone();
            abandoned.chunk_index = 2;
            let claim = cache.claim_fetch(&abandoned).expect("first owner");
            let waiting = cache.wait_fetch(&abandoned);
            drop(claim);
            assert!(matches!(
                waiting.await,
                newvolim_cache::FetchOutcome::Failed(newvolim_cache::FetchFailure {
                    kind: newvolim_cache::FetchFailureKind::Cancelled,
                    ..
                })
            ));
        });
    }

    #[test]
    fn retryable_chunk_failure_allows_exactly_one_replacement_claim() {
        futures::executor::block_on(async {
            let cache = ChunkCache::new(16);
            let request = ChunkRequest {
                layer_id: 1,
                source: source("fixture", "rev1", 0),
                level: 0,
                source_index: 0,
                scalar_encoding: 0,
                ordinal: 0,
                chunk_index: 7,
                chunk_xyz: Xyz::from([0; 3]),
            };
            let owner = cache.claim_fetch(&request).unwrap();
            let first = cache.wait_fetch(&request);
            let second = cache.wait_fetch(&request);
            let failure = newvolim_cache::FetchFailure::retryable("temporary route failure");
            owner.fail(failure.clone());
            assert_eq!(
                first.await,
                newvolim_cache::FetchOutcome::Failed(failure.clone())
            );
            assert_eq!(second.await, newvolim_cache::FetchOutcome::Failed(failure));
            let replacement = cache.claim_fetch(&request).expect("replacement owner");
            assert!(cache.claim_fetch(&request).is_none());
            replacement.complete(vec![9]);
            assert_eq!(cache.get(&request).as_deref(), Some([9].as_slice()));
        });
    }

    #[test]
    fn rays_round_trip_through_their_words_and_the_plan_is_camel_case_json() {
        let ray = PortableRayInterval::new([1.0, 2.0, 3.0], [0.0, 1.0, 0.0], 0.5, 9.0).unwrap();
        let words = ray_words(&[ray]);
        assert_eq!(words.len(), RAY_WORDS);
        assert_eq!(rays_from_words(&words).unwrap(), vec![ray]);
        assert!(rays_from_words(&words[..7]).is_err());
        let json = serde_json::to_value(plan(2, 1)).unwrap();
        assert!(json["layers"][0]["channels"][0].get("ownerBase").is_some());
        assert!(json["levelCounts"].is_array());
        assert_eq!(coarser_levels(&[0, 1], &[2, 2]), Some(vec![1, 1]));
        assert_eq!(coarser_levels(&[1], &[2]), None);
    }
}
