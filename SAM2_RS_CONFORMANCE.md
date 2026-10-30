# sam2-rs conformance and native-training boundary

Status: implementation audit, 2026-10-06

This matrix keeps `sam2-rs` a faithful SAM2 inference translation. Training policy, sampling,
optimizers, job control, evaluation, and model publication belong to Blockflow. Additions to
`sam2-rs` are limited to upstream-equivalent operations and safe access to translated components.

## Current inference surface

| Operation | Native implementation | Current evidence | Training relevance |
| --- | --- | --- | --- |
| SAM2.1 Hiera Tiny/Small/Base+/Large checkpoint validation | `checkpoint.rs`, `Sam2Config::sam2_1` | variant and checkpoint probes in `src/bin` | Base checkpoint must be validated before a child is initialized. |
| Image preprocessing and geometry restoration | `transforms.rs` | individual/batch preparation tests and parity probes | Snapshot crops must use the identical transform and retain `ImageGeometry`. |
| Hiera image encoder and FPN skips | `ImageEncoder` | encoder and variant probes | Frozen-encoder training may cache detached image embeddings and both high-resolution skips. |
| Point, box, and dense-mask prompt encoding | `PromptEncoder` | prompt and static parity probes | Native prompt simulation can use this translated encoder unchanged. |
| Two-way transformer and mask decoder | `MaskDecoder` | transformer, mask, and static parity probes | This is the first trainable scope, but current construction loads constant checkpoint tensors. |
| IoU/object heads and dynamic multimask selection | `MaskDecoder` | decoder output and automatic-mask paths | Loss uses raw logits before dynamic inference selection. |
| Automatic mask generation | `Sam2AutomaticMaskGenerator` | AMG probe | Evaluation only initially; it is not the decoder training target. |
| Ordered-frame propagation and memory | video predictors and state | video parity/probe binaries | Inference is available; temporal training is outside the first native trainer. |

## Implemented native decoder boundary

The earlier blockers are resolved without moving training policy into `sam2-rs`:

- translated image and prompt encoders expose typed, detached `FrozenDecoderInputs`;
- `TrainableMaskDecoder` preserves upstream names in a caller-owned `VarMap` and uses a
  differentiable decoder path;
- decoder overlays are written as safetensors, checked by name and shape, and loaded through the
  ordinary predictor constructor;
- Blockflow owns BCE/Dice/quality losses, AdamW state, class-balanced sampling, durable epoch
  checkpoints, evaluation, and publication; and
- ROZT advertises mask-decoder training for configured Hiera Tiny, Small, Base+, and Large
  revisions. Each configured revision retains its exact variant and checkpoint artifact through
  inference, training, and child-revision loading.

## Ownership after those additions

`sam2-rs` owns translated forward operations, tensor names, shapes, checkpoint compatibility, and
inference loading. Blockflow owns examples, split assignment, prompt simulation, loss composition,
optimizer state, cancellation, progress, evaluation, bundle creation, and registry installation.
No production step invokes Python; pinned Python output may only create or check regression
fixtures.
