use super::layer::AnnotationLayer;

#[derive(Default)]
pub(super) struct AnnotationDataset {
    pub(super) layers: Vec<AnnotationLayer>,
    pub(super) next_layer_id: u64,
    pub(super) revision: u64,
}
