//! Shared typed properties attached to stable scientific subjects.
//!
//! The structs and enums in this module are concrete wire values. Behavioral reuse lives behind
//! the narrow ports in [`ports`]; neither persisted data nor browser messages contain trait
//! objects.

mod image_metadata_adapter;
mod model;
pub mod ports;
pub use ports::PropertyMutationReceipt;

pub use model::{
    FinitePropertyNumber, PropertyAssignment, PropertyBag, PropertyBagEntry, PropertyDefinition,
    PropertyKey, PropertyPatch, PropertyPatchOperation, PropertyPredicate, PropertyProvenance,
    PropertyProvenanceSource, PropertyScope, PropertySourceId, PropertySubject,
    PropertySubjectKind, PropertyValue, PropertyValueKind,
};

#[cfg(test)]
mod tests;
