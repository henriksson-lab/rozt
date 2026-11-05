//! Validated placement output: immutable primitives and their owning authored source records.
use newvolim_protocol::ImageAnnotationOwner;
use newvolim_render::AnnotationPrimitiveBatch;
use newvolim_scene::AnnotationId;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct InstanceAnnotationPrimitives {
    batch: AnnotationPrimitiveBatch,
    owners: HashMap<AnnotationId, ImageAnnotationOwner>,
}
impl InstanceAnnotationPrimitives {
    pub fn new(
        batch: AnnotationPrimitiveBatch,
        owners: HashMap<AnnotationId, ImageAnnotationOwner>,
    ) -> Result<Self, String> {
        let ids = batch
            .spans()
            .iter()
            .map(|span| span.annotation_id())
            .collect::<HashSet<_>>();
        if ids.len() != batch.spans().len()
            || ids.len() != owners.len()
            || ids.iter().any(|id| !owners.contains_key(id))
        {
            return Err("each placed primitive source must have one unique authored owner".into());
        }
        Ok(Self { batch, owners })
    }
    pub(in crate::session) fn into_parts(
        self,
    ) -> (
        AnnotationPrimitiveBatch,
        HashMap<AnnotationId, ImageAnnotationOwner>,
    ) {
        (self.batch, self.owners)
    }
}
