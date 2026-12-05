# Verified surface review links — 2026-11-08

All eight views passed actual served scientific-pixel on/off/restoration checks. Each shows one named label layer; other candidate layers are off. No test annotations were added to published images.

| Sample / layer | 3D | 2D |
|---|---|---|
| 5a source weak | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_cf5df9c3a4a85fe4ab41441e3f1200ab86d8da36966e8c9fd79debe9640dfd35&sharedView=sv_c3cfbbd48cc841259c4d35c13e01ccb3) | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_cf5df9c3a4a85fe4ab41441e3f1200ab86d8da36966e8c9fd79debe9640dfd35&sharedView=sv_af92509f8f3649bdbc326033862d7fd1) |
| 6a source weak | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_55521f2c7326019260a9d48d855ff51ba0865594213e5cf8f1c52a2c8c42df78&sharedView=sv_bb4c5fe07d6e42cba6f6bf7ea2ad4fed) | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_55521f2c7326019260a9d48d855ff51ba0865594213e5cf8f1c52a2c8c42df78&sharedView=sv_3a77153ee86b4025b90a6f7382877c37) |
| 6a mechanical weak | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_55521f2c7326019260a9d48d855ff51ba0865594213e5cf8f1c52a2c8c42df78&sharedView=sv_78b1059a54634443ba35e25b3d85b809) | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_55521f2c7326019260a9d48d855ff51ba0865594213e5cf8f1c52a2c8c42df78&sharedView=sv_1afa949dbccc4b12bae2b65593c01298) |
| 5a C39 comparator | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_cf5df9c3a4a85fe4ab41441e3f1200ab86d8da36966e8c9fd79debe9640dfd35&sharedView=sv_638e6ed119cc4257ae9f303408c51f06) | — |
| 6a C39 comparator | [Open](http://beagle.henlab.org:9876/?dataset=teresa%3A%3Ads_55521f2c7326019260a9d48d855ff51ba0865594213e5cf8f1c52a2c8c42df78&sharedView=sv_50aeb3ad1404494da33532cc3c227be2) | — |

3D weak-layer colors are magenta=1 (down-side candidate), cyan=2 (up-side candidate), amber/yellow=3 (mixed evidence). Zero is unknown. These are weak geometric hypotheses, not human-reviewed truth or established cross-section orientation. The existing 2D renderer uses identity-hash colors, so its palette differs from the 3D semantic colors.

For corrections, select **Labels → New layer**, then **Paint 3D**. Set the AF channel’s 3D mode to **Isosurface** (isovalue around 200 worked on these images). Use a separate reviewed layer; hide other candidate layers when they obscure the tissue. New object creates an ID; subsequent strokes extend it. Alt-drag orbits, Shift-drag pans; Parameters holds overlap controls. Undo/redo applies to a whole stroke.

Live review data and history persist in `/home/mahogny/.local/state/rozt/teresa-review-state` on local ext4; `/tmp/rozt-state` is a compatibility symlink. Source frame and creation revision are recorded in authored-layer metadata. Cold verified backups and deployment receipts remain under `/husky/henriksson/for_imaging_ulf_stitch/rozt/deployment_backups/`.

Old shared views retain their source-revision guards. The fresh views above explicitly admit the current publication epoch after verifying unchanged source metadata fingerprints and calibration. `docs/deployment/SURFACE_REVIEW_PLAN.json` and the prepare/verify scripts reproduce this delivery process.
