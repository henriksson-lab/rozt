//! Syntax-aware guard for proofreading's typed optimistic-concurrency contract.

#[path = "../../../test-support/rust_semantic.rs"]
mod rust_semantic;

use rust_semantic::RustFacts;

#[test]
fn proofreading_keeps_route_failures_typed_and_never_parses_display_text() {
    let controller = RustFacts::parse(include_str!(
        "../src/app/application/session/segmentation/proofread_controller.rs"
    ));
    let session = RustFacts::parse(include_str!("../src/app/application/session/segmentation/proofread.rs"));
    let feature = RustFacts::parse(include_str!("../src/app/features/labels/proofread.rs"));

    assert!(controller.has_enum("ProofreadEditFailure"));
    assert!(controller.contains_type("RouteClientError"));
    assert!(controller.contains_type("ApiProblem"));
    assert!(controller.has_impl_method("ProofreadEditFailure", "current_revision"));
    assert!(!controller.has_method_call("contains"));
    assert!(!session.has_method_call("contains"));
    assert!(!feature.has_method_call("contains"));
}
