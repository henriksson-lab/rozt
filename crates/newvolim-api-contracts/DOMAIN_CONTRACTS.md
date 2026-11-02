# Endpoint domain contract policy

`newvolim-api-contracts::domains` is the supported import surface for application consumers.
Contracts are grouped by semantic owner: `catalog`, `jobs`, `render`, `annotations`, `sam`,
`tracking`, `analysis`, `views`, and `graphs`. Router assembly and contract tooling may use the
cross-domain `domains::registry`; feature code must not use it as a service locator.

The historical `endpoints` module remains a source-compatibility facade. Every domain export is an
explicit re-export of the same marker and DTO, so the split cannot alter HTTP methods, paths,
content types, request bodies, response bodies, or Serde behavior.

## Compatibility inventory and removal evidence

- Route macros still expose uppercase `Endpoint<Body, Response>` constants. Workspace searches
  found no application consumer of those values, but the crate exposes them publicly and there is
  no inventory of external Rust consumers. They therefore remain supported. Removal requires a
  versioned API decision or evidence from all supported downstream consumers, not merely a clean
  workspace search.
- Compatibility routes with a tuple/string `HandlerPath` remain listed by
  `domains::registry::inventory()`. Each carries an owner and a mechanical removal condition: the
  server handler must accept the named `Path` DTO and its route-parity fixture must no longer use
  `HandlerPath`. A workspace search alone is not sufficient because these extractors are used at
  router boundaries.
- `domains::registry::inventory()` is intentionally the only cross-domain registry. New endpoint
  declarations must be assigned to one domain facade and covered by a path/type fixture.

The `domain_contracts` integration test is the architecture guard: facades must use explicit
exports (never glob exports), key paths and Serde forms are pinned, and compatibility constants are
checked against their typed marker paths.
