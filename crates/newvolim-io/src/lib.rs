//! OME-NGFF metadata and coordinate-transform primitives.
//!
//! Transform composition is deliberately independent of stores and rendering. A level's array
//! coordinates can therefore be mapped into a named physical coordinate system before a camera,
//! picker, or renderer sees them.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(feature = "source-http")]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

#[cfg(feature = "source-s3")]
use opendal::{services, Operator};

mod metadata;
pub use metadata::*;

mod source;
pub use source::*;

mod array;
pub use array::*;

mod affine_transform;
pub use affine_transform::AffineTransform;

mod transform_graph;
pub use transform_graph::*;

mod timeline;
pub use timeline::*;

mod pyramid;
pub use pyramid::*;

mod transform_error;
pub use transform_error::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_transform_composes_local_then_shared_transforms() {
        let multiscale = Multiscale {
            axes: vec![
                Axis {
                    name: "z".into(),
                    kind: None,
                    unit: None,
                    discrete: None,
                },
                Axis {
                    name: "y".into(),
                    kind: None,
                    unit: None,
                    discrete: None,
                },
                Axis {
                    name: "x".into(),
                    kind: None,
                    unit: None,
                    discrete: None,
                },
            ],
            coordinate_systems: Vec::new(),
            datasets: vec![MultiscaleDataset {
                path: "0".into(),
                coordinate_transformations: vec![
                    CoordinateTransformation::Scale {
                        scale: vec![5.0, 0.5, 0.5],
                    },
                    CoordinateTransformation::Translation {
                        translation: vec![10.0, 20.0, 30.0],
                    },
                ],
            }],
            name: None,
            coordinate_transformations: vec![CoordinateTransformation::Scale {
                scale: vec![2.0, 2.0, 2.0],
            }],
        };

        assert_eq!(
            level_transform(&multiscale, 0)
                .unwrap()
                .apply(&[1.0, 2.0, 3.0])
                .unwrap(),
            [30.0, 42.0, 63.0]
        );
    }

    #[test]
    fn ngff_06_axes_and_irregular_time_transform_are_not_lost() {
        let metadata = parse_v3_root_metadata(
            br#"{
              "attributes":{"ome":{"version":"0.6","multiscales":[{
                "coordinateSystems":[{"name":"physical","axes":[
                  {"name":"t","type":"time","unit":"second","discrete":false},
                  {"name":"y","type":"space","unit":"micrometer","discrete":false},
                  {"name":"x","type":"space","unit":"micrometer","discrete":false}
                ]},{"name":"native","axes":[
                  {"name":"t","type":"time","unit":"second","discrete":false},
                  {"name":"y","type":"space","unit":"micrometer","discrete":false},
                  {"name":"x","type":"space","unit":"micrometer","discrete":false}
                ]}],
                "datasets":[{"path":"0","coordinateTransformations":[{
                  "type":"sequence","input":{"path":"0"},"output":{"name":"native"},
                  "transformations":[
                    {"type":"scale","scale":[1.0,0.5,0.25]},
                    {"type":"translation","translation":[0.0,2.0,3.0]}
                  ]
                }]}],
                "coordinateTransformations":[{
                  "type":"byDimension","input":{"name":"native"},"output":{"name":"physical"},
                  "transformations":[
                    {"transformation":{"type":"coordinates","path":"coordinateTransformations/time"},"inputAxes":[0],"outputAxes":[0]},
                    {"transformation":{"type":"identity"},"inputAxes":[1,2],"outputAxes":[1,2]}
                  ]
                }]
              }]}}
            }"#,
        )
        .unwrap();
        let multiscale = &metadata.multiscales[0];
        assert_eq!(metadata.version.as_deref(), Some("0.6"));
        assert_eq!(
            multiscale
                .axes
                .iter()
                .map(|axis| axis.name.as_str())
                .collect::<Vec<_>>(),
            ["t", "y", "x"]
        );
        assert_eq!(
            time_coordinate_path(multiscale, 0),
            Some("coordinateTransformations/time")
        );
        assert_eq!(
            level_transform(multiscale, 0)
                .unwrap()
                .apply(&[7.0, 4.0, 8.0])
                .unwrap(),
            [7.0, 4.0, 5.0]
        );
    }

    #[test]
    fn physical_time_selection_has_explicit_boundaries_and_ties() {
        let times = [0.0, 2.0, 9.0];
        assert_eq!(
            select_timeline_index(&times, -1.0, TimeSelectionPolicy::Nearest),
            Some(0)
        );
        assert_eq!(
            select_timeline_index(&times, 5.5, TimeSelectionPolicy::Nearest),
            Some(1)
        );
        assert_eq!(
            select_timeline_index(&times, 8.0, TimeSelectionPolicy::Nearest),
            Some(2)
        );
        assert_eq!(
            select_timeline_index(&times, 1.0, TimeSelectionPolicy::Nearest),
            Some(0)
        );
        assert_eq!(
            select_timeline_index(&times, 1.0, TimeSelectionPolicy::HoldPrevious),
            Some(0)
        );
        assert_eq!(
            select_timeline_index(&times, -1.0, TimeSelectionPolicy::HoldPrevious),
            None
        );
        assert_eq!(
            select_timeline_index(&times, 2.0, TimeSelectionPolicy::ExactOrHide),
            Some(1)
        );
        assert_eq!(
            select_timeline_index(&times, 2.1, TimeSelectionPolicy::ExactOrHide),
            None
        );
        let single = [4.0];
        assert_eq!(
            select_timeline_index(&single, -100.0, TimeSelectionPolicy::Nearest),
            Some(0)
        );
        assert_eq!(
            select_timeline_index(&single, 100.0, TimeSelectionPolicy::HoldPrevious),
            Some(0)
        );
        assert_eq!(
            select_timeline_index(&single, 4.1, TimeSelectionPolicy::ExactOrHide),
            None
        );
    }

    #[test]
    fn affine_inverse_apply_recovers_source_coordinates_and_rejects_singular_matrices() {
        let transform = AffineTransform::from_matrix(vec![
            vec![2.0, 0.0, 10.0],
            vec![0.0, 0.5, -3.0],
            vec![0.0, 0.0, 1.0],
        ])
        .unwrap();
        assert_eq!(
            transform.inverse_apply(&[18.0, -1.0]).unwrap(),
            vec![4.0, 4.0]
        );
        let singular = AffineTransform::from_matrix(vec![
            vec![1.0, 0.0, 0.0],
            vec![0.0, 0.0, 0.0],
            vec![0.0, 0.0, 1.0],
        ])
        .unwrap();
        assert!(matches!(
            singular.inverse_apply(&[1.0, 2.0]),
            Err(TransformError::NonInvertible)
        ));
    }

    #[test]
    fn graph_composes_named_coordinate_systems() {
        let mut graph = TransformGraph::default();
        graph.add_system("voxel").unwrap();
        graph.add_system("stage").unwrap();
        graph.add_system("world").unwrap();
        graph
            .add_edge(TransformEdge {
                from: "voxel".into(),
                to: "stage".into(),
                transform: AffineTransform::from_operations(
                    2,
                    &[CoordinateTransformation::Scale {
                        scale: vec![2.0, 3.0],
                    }],
                )
                .unwrap(),
            })
            .unwrap();
        graph
            .add_edge(TransformEdge {
                from: "stage".into(),
                to: "world".into(),
                transform: AffineTransform::from_operations(
                    2,
                    &[CoordinateTransformation::Translation {
                        translation: vec![10.0, 20.0],
                    }],
                )
                .unwrap(),
            })
            .unwrap();

        assert_eq!(
            graph
                .transform("voxel", "world")
                .unwrap()
                .apply(&[1.0, 2.0])
                .unwrap(),
            [12.0, 26.0]
        );
    }

    #[test]
    fn metadata_parses_standard_ome_ngff_legacy_transforms() {
        let metadata: DatasetMetadata = serde_json::from_str(r#"{
            "multiscales": [{
                "axes": [{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],
                "datasets": [{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5,0.5,0.5]}]}]
            }],
            "omero": {"channels": [{"active":true,"color":"FFFFFF","window":{"start":1,"end":2,"min":0,"max":3}}]}
        }"#).unwrap();

        assert_eq!(metadata.multiscales[0].axes.len(), 3);
        assert_eq!(
            level_transform(&metadata.multiscales[0], 0)
                .unwrap()
                .apply(&[1.0, 2.0, 3.0])
                .unwrap(),
            [5.0, 1.0, 1.5]
        );
        assert!(metadata.omero.unwrap().channels[0].active);
    }

    /// NGFF 0.5 (`attributes.ome`), as written by the ome-zarr-scivis stores: multiscales and
    /// omero both live under `ome`. A 0.4-in-v3 root keeps working, and an `ome` key without
    /// multiscales does not hide legacy attributes.
    #[test]
    fn reads_ngff_0_5_root_metadata_under_the_ome_key() {
        let root = parse_v3_root_metadata(
            br#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"scale0/backpack","coordinateTransformations":[{"scale":[1.25,0.9766,0.9766],"type":"scale"},{"translation":[-233.125,-250.0096,-250.0096],"type":"translation"}]}]}],"omero":{"channels":[{"active":true,"color":"FFFFFF","window":{"start":0,"end":255,"min":0,"max":65535}}]}}}}"#,
        )
        .unwrap();
        assert_eq!(root.multiscales.len(), 1);
        assert_eq!(root.multiscales[0].datasets[0].path, "scale0/backpack");
        assert_eq!(root.multiscales[0].axes[2].name, "x");
        assert_eq!(root.omero.as_ref().unwrap().channels.len(), 1);

        let legacy = parse_v3_root_metadata(
            br#"{"zarr_format":3,"attributes":{"multiscales":[{"axes":[{"name":"x"}],"datasets":[{"path":"0"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(legacy.multiscales[0].datasets[0].path, "0");

        let empty_ome = parse_v3_root_metadata(
            br#"{"zarr_format":3,"attributes":{"ome":{"version":"0.5"},"multiscales":[{"axes":[{"name":"x"}],"datasets":[{"path":"0"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(empty_ome.multiscales[0].datasets[0].path, "0");
    }

    #[test]
    fn reads_v3_and_v2_root_metadata() {
        let v3 = tempfile::tempdir().unwrap();
        std::fs::write(
            v3.path().join("zarr.json"),
            r#"{"zarr_format":3,"attributes":{"multiscales":[{"axes":[{"name":"x"}],"datasets":[{"path":"0"}] }]}}"#,
        )
        .unwrap();
        assert_eq!(
            read_dataset_metadata(v3.path()).unwrap().multiscales[0].axes[0].name,
            "x"
        );

        let v2 = tempfile::tempdir().unwrap();
        std::fs::write(
            v2.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        assert_eq!(
            read_dataset_metadata(v2.path()).unwrap().multiscales[0].axes[0].name,
            "z"
        );
    }

    #[test]
    fn transport_independent_v3_parsers_preserve_metadata_shape() {
        let root = parse_v3_root_metadata(
            br#"{"zarr_format":3,"attributes":{"multiscales":[{"axes":[{"name":"x"}],"datasets":[{"path":"0"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(root.multiscales[0].datasets[0].path, "0");

        let array = parse_v3_array_info(
            br#"{"zarr_format":3,"node_type":"array","shape":[4,5,6],"data_type":"uint16","chunk_grid":{"configuration":{"chunk_shape":[2,3,4]}}}"#,
        )
        .unwrap();
        assert_eq!(array.shape, [4, 5, 6]);
        assert_eq!(array.chunks, [2, 3, 4]);
        assert_eq!(array.dtype, "uint16");
    }

    #[test]
    fn committed_anisotropic_fixture_keeps_axis_scale_and_translation() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/anisotropic.ome.zarr");
        let metadata = read_dataset_metadata(&root).unwrap();
        let multiscale = &metadata.multiscales[0];

        assert_eq!(
            multiscale
                .axes
                .iter()
                .map(|axis| axis.name.as_str())
                .collect::<Vec<_>>(),
            ["z", "y", "x"]
        );
        assert_eq!(
            metadata.omero.as_ref().unwrap().channels[0]
                .window
                .unwrap()
                .end,
            240.0
        );

        let level_zero = level_transform(multiscale, 0).unwrap();
        assert_eq!(
            level_zero.apply(&[2.0, 4.0, 6.0]).unwrap(),
            [11.25, 4.5, 8.0]
        );

        // Coarser levels preserve the physical Z scale; only X/Y are decimated.
        let level_two = level_transform(multiscale, 2).unwrap();
        assert_eq!(
            level_two.apply(&[2.0, 4.0, 6.0]).unwrap(),
            [11.25, 10.5, 17.0]
        );
    }

    #[test]
    fn cells3d_fixture_has_real_pixels_and_an_anisotropic_ngff_pyramid() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let metadata = read_dataset_metadata(&root).unwrap();
        let multiscale = &metadata.multiscales[0];

        assert_eq!(multiscale.datasets.len(), 3);
        assert_eq!(
            multiscale
                .axes
                .iter()
                .map(|axis| axis.name.as_str())
                .collect::<Vec<_>>(),
            ["z", "y", "x"]
        );
        assert_eq!(
            read_array_info(&root, "0").unwrap(),
            ArrayInfo {
                shape: vec![32, 128, 128],
                chunks: vec![8, 32, 32],
                dtype: "uint16".into(),
                order: None,
                compressor: None,
                dimension_separator: None,
            }
        );
        assert_eq!(
            level_transform(multiscale, 0)
                .unwrap()
                .apply(&[1.0, 2.0, 3.0])
                .unwrap(),
            [0.29, 0.52, 0.78]
        );
        assert_eq!(
            level_transform(multiscale, 2)
                .unwrap()
                .apply(&[1.0, 2.0, 3.0])
                .unwrap(),
            [0.58, 2.08, 3.12]
        );
    }

    #[test]
    fn cells3d_raw_v3_chunks_assemble_in_zyx_order_under_a_cap() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let policy = LocalSourcePolicy::new(vec![root.parent().unwrap().to_path_buf()]).unwrap();
        let source = LocalZarrStore::open(&policy, &root, MAX_REMOTE_ASSET_BYTES).unwrap();
        let volume = read_v3_raw_u16_volume(&source, "0", 2 * 32 * 128 * 128).unwrap();
        assert_eq!(volume.dimensions_zyx, [32, 128, 128]);
        assert_eq!(volume.voxels.len(), 32 * 128 * 128);
        let first_chunk = source
            .read_bounded("0/c/0/0/0", MAX_REMOTE_ASSET_BYTES)
            .unwrap();
        assert_eq!(
            volume.voxels[0],
            u16::from_le_bytes([first_chunk[0], first_chunk[1]])
        );
        let next_z_chunk = source
            .read_bounded("0/c/1/0/0", MAX_REMOTE_ASSET_BYTES)
            .unwrap();
        let z8 = 8 * 128 * 128;
        assert_eq!(
            volume.voxels[z8],
            u16::from_le_bytes([next_z_chunk[0], next_z_chunk[1]])
        );
        assert!(matches!(
            read_v3_raw_u16_volume(&source, "0", 1024),
            Err(RawV3U16VolumeError::OutputTooLarge { .. })
        ));
    }

    #[test]
    fn raw_v3_volume_rejects_a_compressed_codec_before_chunk_reads() {
        let allowed = tempfile::tempdir().unwrap();
        let dataset = allowed.path().join("compressed.ome.zarr");
        let array = dataset.join("0");
        std::fs::create_dir_all(&array).unwrap();
        std::fs::write(
            array.join("zarr.json"),
            r#"{
                "shape":[2,2,2], "data_type":"uint16",
                "chunk_grid":{"name":"regular","configuration":{"chunk_shape":[2,2,2]}},
                "chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},
                "codecs":[{"name":"zstd","configuration":{}}]
            }"#,
        )
        .unwrap();
        let policy = LocalSourcePolicy::new(vec![allowed.path().to_path_buf()]).unwrap();
        let source = LocalZarrStore::open(&policy, &dataset, MAX_REMOTE_ASSET_BYTES).unwrap();
        assert!(matches!(
            read_v3_raw_u16_volume(&source, "0", 1024),
            Err(RawV3U16VolumeError::Layout(message))
                if message.contains("little-endian Zarr v3 bytes codec")
        ));
    }

    #[test]
    fn rejects_oversized_root_metadata_before_json_parsing() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("zarr.json"),
            vec![b' '; MAX_ROOT_METADATA_BYTES as usize + 1],
        )
        .unwrap();

        assert!(matches!(
            read_dataset_metadata(root.path()),
            Err(MetadataError::TooLarge { .. })
        ));
    }

    #[test]
    fn reads_v3_array_shape_and_rejects_path_escape() {
        let root = tempfile::tempdir().unwrap();
        let array = root.path().join("0");
        std::fs::create_dir(&array).unwrap();
        std::fs::write(
            array.join("zarr.json"),
            r#"{"shape":[7,11,13],"data_type":"uint16","chunk_grid":{"configuration":{"chunk_shape":[2,3,5]}}}"#,
        )
        .unwrap();
        assert_eq!(
            read_array_info(root.path(), "0").unwrap(),
            ArrayInfo {
                shape: vec![7, 11, 13],
                chunks: vec![2, 3, 5],
                dtype: "uint16".into(),
                order: None,
                compressor: None,
                dimension_separator: None,
            }
        );
        assert!(matches!(
            read_array_info(root.path(), "../escape"),
            Err(MetadataError::InvalidArrayPath(_))
        ));
    }

    #[test]
    fn local_source_policy_requires_an_explicit_containing_root() {
        let allowed = tempfile::tempdir().unwrap();
        let dataset = allowed.path().join("dataset.ome.zarr");
        std::fs::create_dir(&dataset).unwrap();
        let outside = tempfile::tempdir().unwrap();

        let policy = LocalSourcePolicy::new(vec![allowed.path().to_path_buf()]).unwrap();
        assert_eq!(
            policy.authorize(&dataset).unwrap(),
            dataset.canonicalize().unwrap()
        );
        assert!(matches!(
            policy.authorize(outside.path()),
            Err(SourcePolicyError::NotAllowed(_))
        ));
        assert!(matches!(
            LocalSourcePolicy::default().authorize(&dataset),
            Err(SourcePolicyError::NotAllowed(_))
        ));
    }

    #[cfg(all(feature = "source-local", feature = "source-http"))]
    #[test]
    fn source_registry_returns_only_authorized_local_or_https_sources() {
        let allowed = tempfile::tempdir().unwrap();
        let dataset = allowed.path().join("dataset.ome.zarr");
        std::fs::create_dir(&dataset).unwrap();
        std::fs::write(
            dataset.join("zarr.json"),
            r#"{"attributes":{"multiscales":[{"axes":[{"name":"x"}],"datasets":[{"path":"0"}]}]}}"#,
        )
        .unwrap();
        let outside = tempfile::tempdir().unwrap();
        let registry = SourceRegistry::new(
            LocalSourcePolicy::new(vec![allowed.path().to_path_buf()]).unwrap(),
            RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap(),
            1024,
        )
        .unwrap();

        let local = registry.open_local(&dataset).unwrap();
        assert!(matches!(local, DatasetSource::Local(_)));
        assert_eq!(local.read_dataset_metadata().unwrap().multiscales.len(), 1);
        assert!(matches!(
            registry.open_local(outside.path()),
            Err(SourceRegistryError::Local(SourcePolicyError::NotAllowed(_)))
        ));
        let remote = registry
            .open_https("https://data.example.org/study/sample.zarr")
            .unwrap();
        assert!(matches!(remote, DatasetSource::Https(_)));
        assert!(matches!(
            registry.open_https("https://other.example.org/study/sample.zarr"),
            Err(SourceRegistryError::Remote(RemoteStoreError::Root(
                RemoteMetadataError::Policy(RemoteSourcePolicyError::NotAllowed(_))
            )))
        ));
        assert!(matches!(
            SourceRegistry::new(
                LocalSourcePolicy::default(),
                RemoteSourcePolicy::default(),
                0
            ),
            Err(SourceRegistryError::InvalidRemoteAssetByteLimit)
        ));
    }

    #[cfg(feature = "source-s3")]
    #[test]
    fn s3_source_policy_scopes_bucket_profile_and_normal_prefix_before_network_io() {
        for invalid_bucket in [
            "bad..bucket",
            "bucket.-label",
            "bucket.label-",
            "192.168.0.1",
        ] {
            assert!(matches!(
                S3SourcePolicy::new(vec![invalid_bucket.into()], Vec::new()),
                Err(S3SourcePolicyError::InvalidBucket(_))
            ));
        }
        let policy = S3SourcePolicy::new(
            vec!["microscopy-data".into()],
            vec!["newvolim-readonly".into()],
        )
        .unwrap();
        let registry = SourceRegistry::new(
            LocalSourcePolicy::default(),
            RemoteSourcePolicy::default(),
            1024,
        )
        .unwrap()
        .with_s3_policy(policy);
        let source = registry
            .open_s3(
                "microscopy-data",
                "/study/cells3d/",
                "newvolim-readonly",
                Some("eu-north-1"),
            )
            .unwrap();
        assert!(matches!(
            source,
            DatasetSource::S3(ref store)
                if store.bucket() == "microscopy-data" && store.prefix() == "study/cells3d"
        ));
        assert!(matches!(
            source.fetch_asset("../escape"),
            Err(DatasetAssetError::S3(S3StoreError::InvalidAssetPath(_)))
        ));
        assert!(matches!(
            registry.open_s3("other-bucket", "study", "newvolim-readonly", None),
            Err(SourceRegistryError::S3(S3StoreError::Policy(
                S3SourcePolicyError::BucketNotAllowed(_)
            )))
        ));
        assert!(matches!(
            registry.open_s3("microscopy-data", "../escape", "newvolim-readonly", None),
            Err(SourceRegistryError::S3(S3StoreError::InvalidPrefix(_)))
        ));
        assert!(matches!(
            registry.open_s3("microscopy-data", "study", "other", None),
            Err(SourceRegistryError::S3(S3StoreError::Policy(
                S3SourcePolicyError::ProfileNotAllowed(_)
            )))
        ));
        assert!(matches!(
            S3SourcePolicy::new(vec!["BAD_BUCKET".into()], vec!["profile".into()]),
            Err(S3SourcePolicyError::InvalidBucket(_))
        ));
    }

    #[cfg(feature = "source-local")]
    #[test]
    fn authorized_local_sources_expose_only_bounded_normal_assets() {
        let allowed = tempfile::tempdir().unwrap();
        let dataset = allowed.path().join("dataset.ome.zarr");
        let chunk = dataset.join("0/c/0/0");
        std::fs::create_dir_all(chunk.parent().unwrap()).unwrap();
        std::fs::write(&chunk, [1_u8, 2, 3, 4]).unwrap();
        std::fs::write(dataset.join("oversized"), [0_u8; 5]).unwrap();

        let registry = SourceRegistry::new(
            LocalSourcePolicy::new(vec![allowed.path().to_path_buf()]).unwrap(),
            RemoteSourcePolicy::default(),
            1024,
        )
        .unwrap();
        let source = registry.open_local(&dataset).unwrap();
        assert_eq!(source.fetch_asset("0/c/0/0").unwrap(), [1, 2, 3, 4]);
        assert!(matches!(
            source.fetch_asset("../outside"),
            Err(DatasetAssetError::Local(LocalAssetError::InvalidAssetPath(
                _
            )))
        ));
        assert!(matches!(
            read_local_asset(&dataset, "oversized", 4),
            Err(LocalAssetError::TooLarge { limit: 4, .. })
        ));
        assert!(matches!(
            read_local_asset(&dataset, "oversized", 0),
            Err(LocalAssetError::InvalidByteLimit)
        ));
        #[cfg(unix)]
        {
            let outside = allowed.path().join("outside-chunk");
            std::fs::write(&outside, [9_u8]).unwrap();
            std::os::unix::fs::symlink(&outside, dataset.join("symlink-outside")).unwrap();
            assert!(matches!(
                source.fetch_asset("symlink-outside"),
                Err(DatasetAssetError::Local(LocalAssetError::EscapesRoot(_)))
            ));
        }
    }

    #[cfg(feature = "source-http")]
    #[test]
    fn remote_source_policy_allows_only_credential_free_https_origins() {
        let policy = RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap();
        assert_eq!(
            policy
                .authorize("https://data.example.org/study.zarr")
                .unwrap()
                .host_str(),
            Some("data.example.org")
        );
        assert!(matches!(
            policy.authorize("http://data.example.org/study.zarr"),
            Err(RemoteSourcePolicyError::UnsafeUrl(_))
        ));
        assert!(matches!(
            policy.authorize("https://user:secret@data.example.org/study.zarr"),
            Err(RemoteSourcePolicyError::UnsafeUrl(_))
        ));
        assert!(matches!(
            policy.authorize("https://data.example.org:8443/study.zarr"),
            Err(RemoteSourcePolicyError::UnsafeUrl(_))
        ));
        assert!(matches!(
            policy.authorize("https://other.example.org/study.zarr"),
            Err(RemoteSourcePolicyError::NotAllowed(_))
        ));
    }

    #[cfg(feature = "source-http")]
    #[test]
    fn remote_fetch_rejects_unsafe_url_before_network_io() {
        let policy = RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap();
        assert!(matches!(
            fetch_remote_metadata(&policy, "http://data.example.org/metadata"),
            Err(RemoteFetchError::Policy(
                RemoteSourcePolicyError::UnsafeUrl(_)
            ))
        ));
    }

    #[cfg(feature = "source-http")]
    #[test]
    fn remote_root_urls_resolve_metadata_below_the_requested_store() {
        let policy = RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap();
        let root = remote_root_url(&policy, "https://data.example.org/study/sample.zarr").unwrap();
        assert_eq!(root.as_str(), "https://data.example.org/study/sample.zarr/");
        assert_eq!(
            root.join("zarr.json").unwrap().as_str(),
            "https://data.example.org/study/sample.zarr/zarr.json"
        );
        assert!(matches!(
            remote_root_url(&policy, "https://data.example.org/study.zarr?token=secret"),
            Err(RemoteMetadataError::InvalidRootUrl(_))
        ));
    }

    #[cfg(feature = "source-http")]
    #[test]
    fn remote_zarr_store_derives_only_bounded_normal_asset_urls() {
        let policy = RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap();
        let store =
            RemoteZarrStore::new(policy, "https://data.example.org/study/sample.zarr", 1024)
                .unwrap();
        assert_eq!(
            store.asset_url("0/c/1/2/3").unwrap().as_str(),
            "https://data.example.org/study/sample.zarr/0/c/1/2/3"
        );
        for unsafe_asset in ["", "../secret", "/etc/passwd", "0/%2e%2e/secret", "0/a?b"] {
            assert!(matches!(
                store.asset_url(unsafe_asset),
                Err(RemoteStoreError::InvalidAssetPath(_))
            ));
        }
        assert!(matches!(
            RemoteZarrStore::new(
                RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap(),
                "https://data.example.org/study/sample.zarr",
                0,
            ),
            Err(RemoteStoreError::InvalidByteLimit)
        ));
        assert!(matches!(
            fetch_remote_bytes(
                &RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap(),
                "http://data.example.org/chunk",
                1024,
            ),
            Err(RemoteFetchError::Policy(
                RemoteSourcePolicyError::UnsafeUrl(_)
            ))
        ));
    }

    #[cfg(feature = "source-http")]
    #[test]
    fn remote_zarr_array_metadata_rejects_escape_before_fetching() {
        let policy = RemoteSourcePolicy::new(vec!["data.example.org".into()]).unwrap();
        let store = RemoteZarrStore::new(
            policy,
            "https://data.example.org/study/sample.zarr",
            MAX_REMOTE_ASSET_BYTES,
        )
        .unwrap();

        assert!(matches!(
            store.read_array_info("../outside"),
            Err(RemoteStoreError::InvalidAssetPath(_))
        ));
        assert!(matches!(
            store.read_array_info(""),
            Err(RemoteStoreError::InvalidAssetPath(_))
        ));
    }

    #[test]
    fn pyramid_delays_z_for_ten_to_one_voxels() {
        let levels = propose_pyramid([65_536, 65_536, 512], [1.0, 1.0, 10.0], 256).unwrap();
        let factors: Vec<_> = levels.iter().map(|level| level.factors).collect();

        assert_eq!(
            &factors[..6],
            &[
                [1, 1, 1],
                [2, 2, 1],
                [4, 4, 1],
                [8, 8, 1],
                [16, 16, 2],
                [32, 32, 4],
            ]
        );
        assert!(levels.last().unwrap().shape.iter().all(|&size| size <= 256));
    }

    #[test]
    fn pyramid_rejects_non_physical_input() {
        assert_eq!(
            propose_pyramid([8, 8, 8], [1.0, 0.0, 1.0], 4),
            Err(PyramidError::InvalidVoxelSize([1.0, 0.0, 1.0]))
        );
        assert_eq!(
            propose_pyramid([8, 8, 0], [1.0, 1.0, 1.0], 4),
            Err(PyramidError::ZeroDimension)
        );
    }

    #[test]
    fn raw_v3_pyramid_writer_round_trips_anisotropic_levels_and_edge_chunks() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("generated.ome.zarr");
        let level_zero = RawV3U16Volume {
            dimensions_zyx: [2, 2, 4],
            voxels: (1_u16..=16).collect(),
        };
        let levels =
            write_v3_raw_u16_pyramid(&output, &level_zero, [10.0, 1.0, 1.0], [1, 2, 2], 2).unwrap();
        assert_eq!(
            levels.iter().map(|level| level.factors).collect::<Vec<_>>(),
            vec![[1, 1, 1], [2, 2, 1]]
        );
        let raw_root: serde_json::Value =
            serde_json::from_slice(&fs::read(output.join("zarr.json")).unwrap()).unwrap();
        assert_eq!(raw_root["attributes"]["ome"]["version"], "0.5");
        assert!(raw_root["attributes"].get("multiscales").is_none());
        assert!(raw_root["attributes"]["ome"]["multiscales"][0]
            .get("version")
            .is_none());
        for level in 0..levels.len() {
            let array: serde_json::Value = serde_json::from_slice(
                &fs::read(output.join(level.to_string()).join("zarr.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(array["dimension_names"], serde_json::json!(["z", "y", "x"]));
        }
        let metadata = read_dataset_metadata(&output).unwrap();
        assert_eq!(metadata.multiscales[0].datasets.len(), 2);
        assert_eq!(
            level_transform(&metadata.multiscales[0], 1)
                .unwrap()
                .apply(&[1.0, 1.0, 1.0])
                .unwrap(),
            vec![10.0, 2.5, 2.5]
        );
        let policy = LocalSourcePolicy::new(vec![temporary.path().to_path_buf()]).unwrap();
        let source = LocalZarrStore::open(&policy, &output, MAX_REMOTE_ASSET_BYTES).unwrap();
        assert_eq!(
            read_v3_raw_u16_volume(&source, "0", 1024).unwrap(),
            level_zero
        );
        assert_eq!(
            read_v3_raw_u16_volume(&source, "1", 1024).unwrap(),
            RawV3U16Volume {
                dimensions_zyx: [2, 1, 2],
                voxels: vec![4, 6, 12, 14],
            }
        );
        assert!(matches!(
            write_v3_raw_u16_pyramid(&output, &level_zero, [10.0, 1.0, 1.0], [1, 2, 2], 2),
            Err(PyramidWriteError::DestinationNotEmpty(_))
        ));
        let overflowing = temporary.path().join("overflow.ome.zarr");
        assert!(matches!(
            write_v3_raw_u16_pyramid(
                &overflowing,
                &level_zero,
                [10.0, 1.0, 1.0],
                [usize::MAX, 2, 1],
                2,
            ),
            Err(PyramidWriteError::ChunkShapeOverflow(_))
        ));
        assert!(!overflowing.exists());
    }

    #[test]
    fn raw_pyramid_values_and_coordinates_agree_for_native_blocks() {
        // Unequal spacings and signed origins catch axis reversal and lost translations.
        // Check every level against native samples, not recursively against the previous level.
        let temporary = tempfile::tempdir().unwrap();
        let dimensions = [5_usize, 7, 9];
        let spacing = [2.0, 1.0, 0.5];
        let origin = [13.0, -4.0, -2.5];
        for impulse in [false, true] {
            let voxels = (0..dimensions[0])
                .flat_map(|z| {
                    (0..dimensions[1]).flat_map(move |y| {
                        (0..dimensions[2]).map(move |x| {
                            if impulse {
                                if [z, y, x] == [4, 6, 8] {
                                    4096
                                } else {
                                    0
                                }
                            } else {
                                (100 * z + 10 * y + 2 * x) as u16
                            }
                        })
                    })
                })
                .collect();
            let native = RawV3U16Volume {
                dimensions_zyx: dimensions,
                voxels,
            };
            let output = temporary
                .path()
                .join(if impulse { "impulse" } else { "ramp" });
            let levels = write_v3_raw_u16_pyramid_with_origin(
                &output,
                &native,
                spacing,
                origin,
                [2, 3, 4],
                2,
            )
            .unwrap();
            assert!(levels.len() >= 3);
            let metadata = read_dataset_metadata(&output).unwrap();
            let policy = LocalSourcePolicy::new(vec![temporary.path().to_path_buf()]).unwrap();
            let source = LocalZarrStore::open(&policy, &output, MAX_REMOTE_ASSET_BYTES).unwrap();
            for (index, level) in levels.iter().enumerate() {
                let factors = [
                    level.factors[2] as usize,
                    level.factors[1] as usize,
                    level.factors[0] as usize,
                ];
                let actual =
                    read_v3_raw_u16_volume(&source, &index.to_string(), 1_000_000).unwrap();
                assert_eq!(
                    actual.dimensions_zyx,
                    std::array::from_fn(|axis| dimensions[axis].div_ceil(factors[axis]))
                );
                let transform = level_transform(&metadata.multiscales[0], index).unwrap();
                for z in 0..actual.dimensions_zyx[0] {
                    for y in 0..actual.dimensions_zyx[1] {
                        for x in 0..actual.dimensions_zyx[2] {
                            let coarse = [z, y, x];
                            let start: [usize; 3] =
                                std::array::from_fn(|axis| coarse[axis] * factors[axis]);
                            let end: [usize; 3] = std::array::from_fn(|axis| {
                                (start[axis] + factors[axis]).min(dimensions[axis])
                            });
                            let mut samples = Vec::new();
                            for nz in start[0]..end[0] {
                                for ny in start[1]..end[1] {
                                    for nx in start[2]..end[2] {
                                        samples.push(
                                            native.voxels
                                                [nx + dimensions[2] * (ny + dimensions[1] * nz)]
                                                as f64,
                                        );
                                    }
                                }
                            }
                            let expected =
                                (samples.iter().sum::<f64>() / samples.len() as f64).round() as u16;
                            assert_eq!(
                                actual.voxels[x + actual.dimensions_zyx[2]
                                    * (y + actual.dimensions_zyx[1] * z)],
                                expected
                            );
                            let position =
                                transform.apply(&[z as f64, y as f64, x as f64]).unwrap();
                            for axis in 0..3 {
                                // Full blocks are located at their sample centroid. Partial
                                // edge blocks remain on the nominal uniformly spaced lattice.
                                let support_end = start[axis] + factors[axis] - 1;
                                let first = origin[axis] + spacing[axis] * start[axis] as f64;
                                let last = origin[axis] + spacing[axis] * support_end as f64;
                                assert_eq!(position[axis], (first + last) / 2.0);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn raw_pyramid_rejects_nonfinite_geometry_before_creating_output() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("invalid");
        let native = RawV3U16Volume {
            dimensions_zyx: [1, 1, 2],
            voxels: vec![0; 2],
        };
        assert!(matches!(
            write_v3_raw_u16_pyramid_with_origin(
                &output,
                &native,
                [1.0; 3],
                [0.0, f64::NAN, 0.0],
                [1; 3],
                1,
            ),
            Err(PyramidWriteError::InvalidOrigin(_))
        ));
        assert!(!output.exists());
        assert!(matches!(
            write_v3_raw_u16_pyramid_with_origin(
                &output,
                &native,
                [f64::MAX / 2.0; 3],
                [f64::MAX; 3],
                [1; 3],
                1,
            ),
            Err(PyramidWriteError::NonFiniteLevelGeometry)
        ));
        assert!(!output.exists());
    }
}
