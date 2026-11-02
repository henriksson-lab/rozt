//! The access policy: the whitelist of every operation the server performs for a client.
//!
//! Each API route and method is one named [`Operation`] with an [`AccessClass`] and an audit
//! flag. The access gate looks the request's matched route up here before anything else runs:
//!
//! - a route that is not listed is refused, so a new route stays unusable until it is reviewed
//!   and classified here;
//! - read-only accounts get `Public`, `Read` and `View` operations only, so they can never
//!   change data or run jobs;
//! - every permitted call of an audited operation is written to the audit log, with its actor,
//!   before it runs.
//!
//! This table is the one place to review what users are trusted to do. A test checks that it
//! and the router name exactly the same routes.

use newvolim_api_contracts::{endpoints, RouteContract};
use newvolim_protocol::AccessClass::{self, Jobs, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation {
    pub method: &'static str,
    /// The route pattern exactly as the router registers it.
    pub path: &'static str,
    /// Stable name, as written to the audit log (`op:<name>`).
    pub name: &'static str,
    pub access: AccessClass,
    pub audited: bool,
}

const fn op(
    method: &'static str,
    path: &'static str,
    name: &'static str,
    access: AccessClass,
) -> Operation {
    // Every operation that changes data or controls jobs is audited by default.
    let audited = matches!(access, Write | Jobs);
    Operation {
        method,
        path,
        name,
        access,
        audited,
    }
}

/// Policy exceptions are intentionally keyed by the contract's stable operation id. Everything
/// else—including method, path, access class, name and default audit behavior—is generated from
/// the endpoint inventory.
#[derive(Clone, Copy)]
struct OperationOverride {
    operation_id: &'static str,
    audited: bool,
}

const OVERRIDES: &[OperationOverride] = &[
    OperationOverride {
        operation_id: <endpoints::LegacyLabelsPaint as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamPreview as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaList as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaCreate as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaRead as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaEdit as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaPreview as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamWorkAreaClear as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamMaskSessionCreate as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamMaskSessionEdit as RouteContract>::OPERATION_ID,
        audited: false,
    },
    OperationOverride {
        operation_id: <endpoints::LegacySamMaskSessionDelete as RouteContract>::OPERATION_ID,
        audited: false,
    },
];

pub fn operations() -> &'static [Operation] {
    static OPERATIONS: std::sync::OnceLock<Vec<Operation>> = std::sync::OnceLock::new();
    OPERATIONS.get_or_init(|| {
        endpoints::inventory()
            .map(|route| {
                let mut operation = op(
                    route.method.as_str(),
                    route.path,
                    route.operation_id,
                    route.access,
                );
                if let Some(exception) = OVERRIDES
                    .iter()
                    .find(|exception| exception.operation_id == route.operation_id)
                {
                    operation.audited = exception.audited;
                }
                operation
            })
            .collect()
    })
}

/// The operation a request performs, by method and the router's matched route pattern.
/// `HEAD` is answered by `GET` handlers and is classified as the `GET` operation.
pub fn lookup(method: &str, matched_path: &str) -> Option<&'static Operation> {
    let method = if method == "HEAD" { "GET" } else { method };
    operations()
        .iter()
        .find(|operation| operation.method == method && operation.path == matched_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::AccessClass::{Public, Read};
    use std::collections::BTreeSet;

    /// `(method, path)` of every route `app_router` registers, read from its source so a route
    /// added there without a policy entry fails here rather than only at run time.
    fn router_routes() -> BTreeSet<(String, String)> {
        let source = include_str!("bootstrap.rs");
        let start = source.find("fn app_router(").expect("app_router exists");
        let end = start
            + source[start..]
                .find(".route_layer(")
                .expect("gate layer exists");
        let body = &source[start..end];
        assert!(
            !body.contains(".route("),
            "app_router must register API paths through contract_route"
        );
        assert!(
            !body.contains(".typed_json_route"),
            "named contracts must use the signature-bound adapter"
        );
        assert!(
            !body.contains(".contract_route"),
            "every production route must bind its real handler signature"
        );
        assert!(
            !body.contains("\"/v1/"),
            "app_router contains an independent /v1 path literal"
        );
        let mut routes = BTreeSet::new();
        let mut rest = body;
        const CONTRACT_PREFIX: &str = "route::<endpoints::";
        while let Some(start) = rest.find(CONTRACT_PREFIX) {
            rest = &rest[start + CONTRACT_PREFIX.len()..];
            let generic_end = rest.find('>').expect("contract route marker");
            let marker = rest[..generic_end]
                .split(',')
                .next()
                .expect("contract marker name")
                .trim();
            let route = endpoints::inventory()
                .find(|route| route.marker == marker)
                .unwrap_or_else(|| panic!("undeclared contract route marker: {marker}"));
            let call = &rest[generic_end + 1..];
            let open = call.find('(').expect("contract route handler");
            let mut depth = 1;
            let close = call[open + 1..]
                .bytes()
                .position(|byte| {
                    match byte {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .expect("balanced contract route handler");
            let handler = &call[open + 1..open + 1 + close];
            assert!(
                !["get(", "post(", "put(", "patch(", "delete("]
                    .iter()
                    .any(|token| handler.contains(token)),
                "contract route {marker} embeds an unchecked MethodRouter"
            );
            routes.insert((route.method.as_str().to_owned(), route.path.to_owned()));
            rest = &rest[generic_end + 1..];
        }
        routes
    }

    #[test]
    fn the_policy_and_the_router_name_the_same_operations() {
        let routes = router_routes();
        assert!(routes.len() > 190, "parsed only {} routes", routes.len());
        let policy: BTreeSet<(String, String)> = operations()
            .iter()
            .map(|op| (op.method.to_owned(), op.path.to_owned()))
            .collect();
        let unlisted: Vec<_> = routes.difference(&policy).collect();
        assert!(
            unlisted.is_empty(),
            "routes without a policy entry: {unlisted:?}"
        );
        let stale: Vec<_> = policy.difference(&routes).collect();
        assert!(
            stale.is_empty(),
            "policy entries without a route: {stale:?}"
        );
        assert_eq!(policy.len(), operations().len(), "duplicate policy entries");
        let names: BTreeSet<_> = operations().iter().map(|op| op.name).collect();
        assert_eq!(names.len(), operations().len(), "duplicate operation names");
        let inventory: BTreeSet<_> = endpoints::inventory()
            .map(|route| (route.method.as_str().to_owned(), route.path.to_owned()))
            .collect();
        assert_eq!(inventory, policy, "route inventory and policy drifted");
        assert_eq!(
            inventory.len(),
            endpoints::inventory().count(),
            "duplicate route contracts"
        );

        assert_eq!(
            OVERRIDES.len(),
            OVERRIDES
                .iter()
                .map(|item| item.operation_id)
                .collect::<BTreeSet<_>>()
                .len(),
            "duplicate policy overrides"
        );
        for exception in OVERRIDES {
            assert!(
                endpoints::inventory().any(|route| route.operation_id == exception.operation_id),
                "override without a route: {}",
                exception.operation_id
            );
        }
    }

    #[test]
    fn read_only_accounts_never_change_data_or_run_jobs() {
        for operation in operations() {
            let changes = matches!(operation.access, Write | Jobs);
            assert_eq!(
                operation.access.permits(true),
                !changes,
                "{}",
                operation.name
            );
            assert!(operation.access.permits(false), "{}", operation.name);
            // A GET must not be able to change anything.
            if operation.method == "GET" {
                assert!(
                    matches!(operation.access, Public | Read),
                    "{} is a GET classified {:?}",
                    operation.name,
                    operation.access
                );
            }
        }
        for name in [
            <endpoints::SubmitJob as RouteContract>::OPERATION_ID,
            <endpoints::LegacyJobsRetry as RouteContract>::OPERATION_ID,
            <endpoints::LegacyJobsCancel as RouteContract>::OPERATION_ID,
            <endpoints::LegacyJobsClear as RouteContract>::OPERATION_ID,
        ] {
            let operation = operations().iter().find(|op| op.name == name).unwrap();
            assert_eq!(operation.access, Jobs);
            assert!(operation.audited);
        }
        assert_eq!(
            lookup("HEAD", "/v1/datasets").unwrap().name,
            <endpoints::ListDatasets as RouteContract>::OPERATION_ID
        );
        assert!(lookup("POST", "/v1/datasets").is_none());
    }

    #[test]
    fn declared_route_inventory_and_access_policy_agree() {
        for route in endpoints::inventory() {
            let operation = lookup(route.method.as_str(), route.path)
                .unwrap_or_else(|| panic!("declared route missing from policy: {}", route.path));
            assert_eq!(operation.access, route.access, "{}", route.path);
        }
    }
}
