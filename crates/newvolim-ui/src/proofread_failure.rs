//! Native, transport-independent classification of proofreading concurrency failures.

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevisionConflict {
    pub(crate) current_revision: u64,
    pub(crate) message: String,
}

pub(crate) fn classify_revision_conflict(
    status: u16,
    problem: &newvolim_protocol::ApiProblem,
) -> Option<RevisionConflict> {
    if status != 409 || !problem.is_revision_conflict() {
        return None;
    }
    Some(RevisionConflict {
        current_revision: problem.current_revision?,
        message: problem.message.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_revision_conflict_carries_the_authoritative_revision() {
        let problem = newvolim_protocol::ApiProblem::revision_conflict("stale edit", 23);
        assert_eq!(
            classify_revision_conflict(409, &problem),
            Some(RevisionConflict {
                current_revision: 23,
                message: "stale edit".into(),
            })
        );
    }

    #[test]
    fn unrelated_or_malformed_conflicts_do_not_request_refresh() {
        let unrelated = newvolim_protocol::ApiProblem::new("conflict", "different conflict");
        assert_eq!(classify_revision_conflict(409, &unrelated), None);

        let mut malformed = newvolim_protocol::ApiProblem::new(
            newvolim_protocol::REVISION_CONFLICT_PROBLEM_CODE,
            "missing revision",
        );
        malformed.current_revision = None;
        assert_eq!(classify_revision_conflict(409, &malformed), None);
        assert_eq!(
            classify_revision_conflict(
                400,
                &newvolim_protocol::ApiProblem::revision_conflict("wrong status", 8)
            ),
            None
        );
    }
}
