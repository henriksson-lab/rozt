# Source-aware dataset catalog

Status: implemented  
Date: 2026-10-21  
Scope: ROZT server discovery API and first page

## Implementation status (2026-10-21)

Implemented for local sources. `--catalog-source ID=DIR` creates stable named sources while legacy
`--dataset-dir DIR` remains supported. Dataset and plate catalog rows carry `sourceId`; source
records expose kind and action capabilities without exposing filesystem paths. Longest-root
ownership keeps nested sources deterministic, and unmatched explicit aliases have a synthetic
source boundary.

The first page now shows source tabs without an aggregate tab, remembers the active source, scopes
the directory tree, plate decoration, counts, selection controls, and bulk metadata edits to that
source, and retains selection while switching tabs. Server URL and connection actions sit in a
separate row beneath the source pane. Existing dataset IDs and URLs remain unchanged.

S3 and remote catalog adapters remain future work. Their enum variants already exist in the UI
contract and the browser operates on capabilities and source-tagged rows, so those adapters do not
require another first-page data model.

## Goal

Treat each configured dataset location as a first-class catalog source. The first page presents one
source at a time in tabs, retaining the directory tree and metadata table within that source. It
does not add an aggregate **All** tab. Connection controls sit below the source pane because they
apply to the ROZT server connection, rather than to one dataset source.

The first implementation covers local directories. Its public representation also leaves room for
S3 prefixes and remote catalog servers without fixing their storage, authentication, pagination,
or query protocols prematurely.

## User interface

- Show a compact tab for every source. A tab contains its source display name and image count.
- Select the first source initially and remember the selected source in browser storage. Fall back
  to the first available source when a configured source disappears.
- Keep search, metadata filters, selection, bulk metadata editing, columns, directory expansion,
  plates, and rescan inside the selected source.
- Selection is retained while switching tabs, but selection and bulk edits shown in the toolbar
  apply to the active source. This avoids an invisible cross-source edit.
- Keep folders collapsed initially, independently for each source.
- Show source-specific empty and scan-error states inside that source's pane.
- Place server address and **Connect** controls in a separate row below the pane.
- Do not provide an **All** tab. Cross-source search can be designed later if users demonstrate a
  need and its scope can be made unambiguous.

## API shape

Extend `GET /v1/datasets` and the rescan/metadata-refresh responses with browser-safe sources:

```rust
pub struct CatalogSource {
    pub id: String,
    pub display_name: String,
    pub kind: CatalogSourceKind,
    pub capabilities: CatalogSourceCapabilities,
    pub error: Option<String>,
}

pub enum CatalogSourceKind {
    Local,
    S3,
    RemoteCatalog,
}
```

Every dataset and plate entry carries `source_id`. No filesystem root, S3 credentials, or remote
server credential is returned. Capabilities describe actions such as refresh and metadata writes;
the browser must not infer them from `kind`.

Dataset IDs remain unchanged in this step. This preserves existing URLs, bookmarks, annotations,
jobs, and cross-dataset analysis references. `source_id` plus dataset ID is the catalog identity at
the API boundary. Before two sources may expose colliding dataset IDs, the server registry must
move to opaque or source-qualified IDs in a separate migration with redirects for old URLs.

The source object is intentionally transport-neutral. Future source adapters implement discovery
and resolution behind the server catalog:

- local directory adapter: recursive OME-Zarr discovery;
- S3 adapter: bounded prefix or manifest discovery with credentials held by the server;
- remote catalog adapter: server-to-server listing and resolution, with a versioned protocol still
  to be designed.

UI code consumes `CatalogSource` and source-tagged rows rather than branching on local paths. A
remote catalog server may later maintain its own database and multi-user index while looking like
another source to this page.

## Configuration

Add repeatable `--catalog-source ID=DIR` for named local roots. Retain `--dataset-dir DIR` as a
compatible shorthand. Legacy source IDs are derived deterministically from the root's final path
component, with a stable digest suffix only when names collide. Explicit `--dataset NAME=PATH`
entries are placed under the closest configured source; unmatched entries appear in a synthetic
`Explicit datasets` source.

Job output roots that are inside a catalog source remain in that source. A distinct output root is
shown as its own source, using the configured output-root ID as its stable ID.

## Server model

Introduce one internal `CatalogSourceConfig` per source with an ID, display name, local root, and
capabilities. Dataset discovery still publishes one atomic registry snapshot, but entries retain
which source produced them. Root matching uses the longest containing root, so nested configured
roots have deterministic ownership.

Rescan may continue to scan all sources in this version. The response is source-partitioned and
the contract permits a later per-source refresh route. Errors should eventually be recorded per
source so one unavailable S3 bucket or catalog server cannot hide healthy sources.

## Correctness rules

1. Each returned dataset and plate references a returned source ID.
2. Browser paths are relative to that source and never expose host paths.
3. A dataset is shown in exactly one source, chosen by longest-root ownership.
4. Source switches cannot change dataset IDs or current viewer sessions.
5. Bulk actions cannot silently include selected rows from an inactive source.
6. Credentials and raw local roots never cross the catalog API.
7. Existing dataset URLs remain valid during this implementation.

## Implementation stages

1. Add protocol types, named local source configuration, source assignment, and API serialization.
2. Partition the first-page tree table into source tabs and scope its controls to the active tab.
3. Move connection controls below the pane and persist the active source ID.
4. Add focused serialization and source-assignment tests, build release UI/server, and restart the
   configured public server.
5. Later: per-source refresh/errors, S3 adapter, remote catalog adapter and its versioned API,
   pagination, and a deliberate migration to opaque source-qualified dataset IDs.

