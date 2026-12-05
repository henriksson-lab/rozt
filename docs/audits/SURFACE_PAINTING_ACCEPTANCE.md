# Surface painting acceptance — 2026-11-08

Release-only validation uses a dedicated server on `127.0.0.1:9878`, a staging UI bundle under `target/surface-paint-ui-dist`, and disposable state under `/tmp/rozt-surface-paint-acceptance/state`. Shared servers on 9876/9877 were not restarted.

## Reproducible browser driver

`scripts/test_surface_paint_browser.py` drives real Chrome with the repository CDP harness. It creates a zero-filled annotation layer, paints a new object on a rendered image isosurface, extends the selected ID, erases, undoes/redoes, and checks repeated orbit/pan updates. The scientific-pixel oracle reads only the visible volume canvas, excludes ribbon/cursor/axis overlays, requires grayscale tissue content and nonflat intensity statistics, and requires painted scientific pixels to change. Each paint response is captured and must succeed.

Fixture commands:

```
python scripts/test_surface_paint_browser.py --dpr 1
python scripts/test_surface_paint_browser.py --dpr 2 --output /tmp/rozt-surface-paint-acceptance/browser-dpr2
```

The fixture contains two disjoint spheres aligned along viewing depth, with positive anisotropic XYZ spacing `[4,2,3]` and nonzero XYZ origin `[11,-9,7]` micrometers. Both DPR cases passed creation, painting/correction, whole-drag history, and camera interaction with no JavaScript exceptions. The initial stroke changed 16 voxels. Persisted nonzero edits occupied Z indices 33–34 on the front sphere; the rear sphere remained untouched. SHA-256 hashes of all six source files remained unchanged. Authored layers contain Zarr metadata and no source-volume chunks.

Exploratory local timing for DPR1: first useful scientific frame about 2.2 seconds including page startup; three orbit/pan checks changed scientific pixels in approximately 28–41 ms. These numbers are diagnostics, not a hardware-qualified performance guarantee. Request and response traces and scientific-only before/after PNGs are retained in the output directories above.

## Release tests

Focused tests pass for visibility/back-wall/other-image occlusion; anisotropy/nonzero origin; proper 180-degree turnover; grid mismatch rejection; persistent whole-stroke history and fresh IDs; and metadata-only layer creation/re-discovery preserving signed metadata.

The hardware-only regression `rendered_surface_depth_and_rays_cover_the_requested_extent` was explicitly run and passed on the native Vulkan path. It renders an actual anisotropic, translated sphere, verifies full depth/ray arrays and finite hits, and verifies ordinary display frames retain identical depths without materializing CPU rays.

The browser discovered and corrected two implementation issues: a transient-control-owned async creation callback, and calling the ordinary lazy-ray display route for picking. Picking now opts into rays at the shared renderer boundary; ordinary display remains unchanged.

## Real-data acceptance and remaining cases

Real Ahlgren 5a passes the complete creation/paint/extend/erase/undo/redo/motion workflow at zoom 0.683 and isovalue 200. The initial stroke painted 5264 voxels; three commits took approximately 0.9–1.0 seconds. Scientific-only screenshots show the colored patch aligned with the visible tissue surface. Repeated camera updates changed pixels in approximately 61–211 ms, without JavaScript exceptions.

Whole-face default-view Ahlgren 5a acceptance passed at zoom 1 and isovalue 200 with the full tissue in view. The first stroke changed 12359 voxels; three successful commits took 1.20–1.40 seconds. Whole-drag undo/redo, extending the selected ID, erase, and repeated camera movement passed without JavaScript or server validation errors. Scientific updates appeared in approximately 54–217 ms. Peak isolated-server RSS was about 2.0 GiB; aggregate RTX 5000 GPU use was 5.9–6.2 GiB including concurrent unrelated workloads, so it is not a per-brush memory attribution.

The shared scene WGPU recorder now uses bounded two-dimensional dispatch, fixing its previous 65535-workgroup limit above roughly 4.19 million pixels. An actual 2049×2048 GPU regression passes, including positive in-source ray/depth hits across the flattened row boundary; ordinary frames retain matching depths without CPU rays. Adaptive picking now uses the existing shared 16M-pixel renderer budget and exact candidate-voxel deduplication; fine-grid visibility/candidate limits remain in force. A separate empty-mask producer defect is fixed: newly authored and fully erased annotations produce no renderable mask, avoiding invalid empty native allocations.

Chrome in this environment reports WebGPU unavailable and falls back to server frames. Browser-native WebGPU painting therefore remains unverified; server-rendered painting has the complete exercised workflow. Existing negative-axis-scale renderer admission remains a separate limitation.

## Production deployment and persistence

Port 9876 runs the release binary and a versioned UI selected by `scripts/serve-teresa.sh`; `ROZT_PAGE_DIR` and `ROZT_STATE_DIR` are configurable. Port 9877 retains its prior process, configuration, backend and shared static assets. Served brush controls and hidden advanced parameters were verified on published 5a without creating annotations there.

Live review state is `/home/mahogny/.local/state/rozt/teresa-review-state` on local ext4, with `/tmp/rozt-state` as compatibility symlink. Complete latest state was hash-verified during migration; SQLite quick/full integrity checks, WAL replay and table counts passed. Collections retained 8 rows; recovered SAM work areas retained 0 rows. Previously unlinked-but-open SAM SQLite files were recovered while every service thread was frozen, validated on a separate copy, and preserved as immutable raw DB/WAL/SHM backups before handles were closed. All cold snapshots remain under `/husky/henriksson/for_imaging_ulf_stitch/rozt/deployment_backups/`. No source data or prior state was deleted.

The initial Husky copy is retained as a cold backup, not live WAL storage: the mount is NFS4 and [SQLite WAL requires local shared-memory semantics](https://sqlite.org/wal.html). The final whole-state root therefore follows the existing persistent local XDG convention. Detailed build hashes, arguments, manifests and recovery receipts are in `docs/deployment/SURFACE_PAINTING_DEPLOYMENT.json`.

After label publication, all eight fresh single-layer views passed actual served pixel tests: source-only 5a/6a in 2D and 3D, optional mechanical 6a in 2D and 3D, and both C39 3D comparators. Every label-off image returned exactly to its AF-only baseline; 2D views attempted zero volume requests. Standard absent native chunks returned ID0 through the served value API in all three weak layers. Screenshots were actually inspected. New weak layers cover much more of the tissue surface than C39; these tests establish delivery/alignment of overlays, not biological correctness. New URLs are in `docs/deployment/SURFACE_REVIEW_URLS.md`. Old immutable bookmarks retain their stale-owner guards; fresh copies explicitly admit unchanged metadata fingerprints/calibration at current publication epochs.
