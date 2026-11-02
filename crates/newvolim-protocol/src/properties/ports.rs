//! Narrow application/storage ports over the concrete property contracts.
//!
//! Domains implement only capabilities they support. In particular, measured column sources need
//! not implement mutation, and implementations should resolve a source once rather than dispatching
//! dynamically for every row.

use super::{
    PropertyDefinition, PropertyPatch, PropertyQueryRequest, PropertyReadRequest, PropertyRow,
    PropertyScope, PropertySelection, PropertySubject, PropertySubjectKind,
};

pub trait PropertySubjectAdapter {
    fn property_subject(&self) -> PropertySubject;
}

pub trait PropertySchemaSource {
    type Error;

    fn property_definitions(
        &self,
        scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error>;
}

pub trait PropertySubjectResolver {
    type Error;

    fn validate_property_subject(
        &self,
        scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error>;
}

pub trait PropertyQuerySource {
    type Error;

    fn read_properties(
        &self,
        request: PropertyReadRequest,
    ) -> Result<Vec<PropertyRow>, Self::Error>;

    fn query_properties(
        &self,
        request: PropertyQueryRequest,
    ) -> Result<PropertySelection, Self::Error>;
}

pub trait PropertyMutationPort {
    type Error;
    type Revision;

    fn patch_properties(
        &self,
        expected: Self::Revision,
        patch: PropertyPatch,
    ) -> Result<PropertyMutationReceipt<Self::Revision>, Self::Error>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PropertyMutationReceipt<R> {
    pub revision: R,
    pub changed: bool,
}
