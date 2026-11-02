pub(crate) mod contracts;

#[cfg(not(feature = "label-map-types"))]
pub(crate) mod map_wire;

#[cfg(feature = "label-map-types")]
pub mod label_map {
    pub use ngff_label_map_impl::{
        DomainId, EditOp, EntityKey, Generation, IdScope, IdentityDomain, IdentityGraph,
        IdentityGraphMetadata, RelationDescriptor, RelationGeneration, RelationKind, ScopedId,
        TrackingEdit, TrackingEditOperation, UnmappedBehavior,
    };
}

#[cfg(not(feature = "label-map-types"))]
pub mod label_map {
    pub use super::map_wire::{
        DomainId, EditOp, EntityKey, Generation, IdScope, IdentityDomain, IdentityGraphMetadata,
        RelationDescriptor, RelationGeneration, RelationKind, ScopedId, TrackingEdit,
        TrackingEditOperation, UnmappedBehavior,
    };
}
