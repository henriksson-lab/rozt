pub(crate) mod contracts;
pub(crate) mod map_wire;

/// Stable label-identity wire DTOs owned by the protocol crate.
///
/// Graph resolution and mutation algorithms intentionally are not exported here. Implementation
/// crates adapt these values to their chosen label-map engine without changing public API types.
pub mod label_map {
    pub use super::map_wire::{
        DomainId, EditOp, EntityKey, Generation, IdScope, IdentityDomain, IdentityGraphMetadata,
        RelationDescriptor, RelationGeneration, RelationKind, ScopedId, TrackingEdit,
        TrackingEditOperation, UnmappedBehavior,
    };
}
