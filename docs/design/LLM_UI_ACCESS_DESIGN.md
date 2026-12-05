# LLM access to ROZT

Status: design proposal, 2026-10-30. This document does not authorize an LLM to bypass ROZT's
normal authentication, access policy, revision checks, or user confirmation.

## Outcome

ROZT should expose one typed assistant tool system with two front ends:

1. an optional, resizable command drawer at the bottom of ROZT; and
2. an MCP server for a user's Codex, Claude, or other MCP client.

Both must use the same Rust tool registry and executors. They must not automate the DOM, invent
HTTP requests, accept arbitrary shell/Rust code, or give a model unrestricted filesystem access.
The model chooses among narrow tools; ROZT validates, authorizes, budgets, executes, and audits
each call.

The first useful release should answer questions about the open data, adjust reversible display
settings, inspect a bounded image region, and prepare annotation edits for visual confirmation.

## Existing pieces to build on

- `newvolim_protocol::ViewerSnapshot` is a versioned, validated description of the scientific
  scene, workspace, channel windows, image instances, overlays, and analysis view. The UI already
  has `current_viewer_snapshot` and `apply_viewer_snapshot`, and bookmarks/shared views persist the
  same type.
- `SceneSnapshot` already gives stable camera, focus, time, slices, channels, labels, objects, and
  overlay state. It should be the source for assistant context, not a parallel interpretation of
  UI controls.
- Protocol types generally use `serde(rename_all = "camelCase", deny_unknown_fields)` and many
  derive `schemars::JsonSchema`. Job payload schemas are already generated from Rust types. This is
  the right way to prevent another hand-maintained camelCase contract.
- Mutating label, SAM, tracking, lineage, metadata, bookmark, and movie requests already carry
  source or expected revisions. Assistant edits must preserve those optimistic-concurrency checks.
- `access_policy.rs` is fail closed: every route has a named `AccessClass`, and write/job calls are
  normally audited. Assistant tools should be classified in the same manner and ultimately call
  the same domain services, not privileged copies of them.
- Bounded image operations already exist: thumbnails, object crops, plane profiles,
  `portable_plane_crop_rgba`, and binary plane chunks. The source/session cache can serve assistant
  crops without adding an independent image loader.

## Concrete architecture

```text
in-app prompt                  Codex / Claude / local agent
      |                                  |
      | assistant run API                | MCP
      v                                  v
  model orchestrator  <---------->  assistant tool registry
      |                                  |
 provider adapter               policy + budgets + audit
      |                         /                     \
 remote/local model      server executors        live-tab bridge
                         datasets/annotations     transient UI state
```

Add three modules/crates with dependencies pointing inward:

- `newvolim-assistant-protocol`: versioned context, commands, tool arguments/results, risk and
  confirmation types. Derive Serde and JSON Schema from every wire type.
- `newvolim-assistant-core`: tool registry, validation, capability/policy intersection, budgets,
  audit records, orchestration, and provider-neutral conversation events.
- `newvolim-mcp`: a thin MCP adapter over the registry. It must contain no separate business
  logic. A server feature can expose it over the supported MCP transport; a small stdio connector
  may connect a desktop agent to a remote ROZT server.

The UI adds a `UiCommandExecutor` over existing `Session` methods. It is the only code allowed to
change transient browser state. Server tools invoke existing stores/domain services directly.

### One generated tool registry

Each registered tool has:

```rust
struct AssistantToolSpec {
    name: &'static str,
    description: &'static str,
    input_schema: RootSchema,       // generated with schemars
    output_schema: RootSchema,
    execution: ExecutionTarget,     // Server or LiveTab
    access: AccessClass,
    risk: AssistantRisk,
    limits: ToolLimits,
}
```

The corresponding handler deserializes into its concrete Rust input type with unknown fields
rejected. MCP schemas, model tool schemas, internal HTTP bodies, and contract fixtures are emitted
from this registry. Never maintain a second handwritten tool schema.

Use stable IDs (`dataset_id`, `instance_id`, layer key/ID, object entity key, source revision), not
display labels or filesystem paths. Every response includes `schema_version`, `tool_call_id`, and
the revisions on which it was based.

## Live browser sessions

The server cannot infer the state of a particular tab. A browser tab therefore registers a live
assistant session and maintains an event channel to the server. Its context contains a monotonically
increasing `ui_revision` and a sanitized `ViewerSnapshot` plus selections/loading state.

An external agent is paired explicitly:

1. The user selects **Connect assistant** in that tab.
2. ROZT creates a short-lived, single-use pairing code scoped to the authenticated principal and
   tab. It is not placed in shared-view URLs or persisted in bookmarks.
3. The MCP connector exchanges the code for a revocable capability token and maintains a heartbeat.
4. Every UI command includes `session_id` and `expected_ui_revision`; stale commands fail with a
   fresh context summary rather than being applied to a different view.

Pairing is required even when dataset reads are public: permission to read a server is not
permission to control somebody's browser tab. With no live tab, server queries still work, but UI
commands return `live_tab_required`.

In-app prompts are automatically paired to their own tab. The prompt UI is a bottom command drawer,
collapsed by default, rather than another scientific-view pane. It should behave like a restrained
terminal: drag its top edge to resize it, offer compact/half-height/maximized presets, remember its
height per browser, and stream assistant text and tool activity. The input remains pinned to the
bottom. A run can be interrupted without closing the drawer. Tool calls, pending confirmations,
errors, undo, provider/model, connection state, and remaining budget must be visible without turning
the transcript into raw protocol logs. Keyboard focus in the drawer suppresses viewer shortcuts.
Closing it hides rather than destroys the conversation; an explicit **New conversation** resets it.

The drawer is a presentation and routing surface, not a terminal emulator: it must not expose a
general shell, accept ANSI control sequences, or let model output become executable input.

### Personal Codex and Claude subscriptions

A personal ChatGPT/Codex or Claude Pro/Max subscription is not an API key and ROZT must neither ask
for nor copy the provider's OAuth/session credentials. The supported architecture is a small
`rozt-assistant` connector that runs under the user's OS account on a user-controlled execution
host. This is normally their laptop, but it may equally be a remote workstation/server account:

1. The user installs and signs in to Codex or Claude Code normally on that execution host using
   their subscription.
2. In the drawer they choose **Connect personal agent** and receive a short-lived pairing command or
   code.
3. `rozt-assistant connect <server> <code> --provider codex|claude` opens an outbound authenticated
   connection to ROZT. No inbound port on the execution host is required. The execution host may be
   the ROZT host when the user has their own account there; it remains a per-user connector and
   credential store, not a shared ROZT-server login.
4. Drawer prompts and typed ROZT tool results are relayed to the connector. The connector drives the
   installed provider harness using its supported structured interface: Codex app-server is preferred
   for persistent streamed conversations (with `codex exec --json` as a bounded fallback); Claude can
   use print/stream-JSON mode. The harness connects to the same ROZT MCP tool registry.
5. Text, tool activity, approval requests, cancellation, and the final answer stream back into the
   drawer. Provider credentials never enter the browser or ROZT server.

This uses the subscription's included Codex/Claude allowance and is subject to that plan's rolling
limits; it is not unlimited and must not silently fall back to paid API usage. The connector reports
which authentication/billing mode the provider says is active when available. ROZT should offer
**subscription only** as the default and require an explicit local opt-in before any provider CLI is
allowed to switch to API/usage-credit billing.

Keep two related workflows:

- **Integrated drawer:** the connector supplies the model while ROZT supplies the conversation UI.
- **External agent UI:** Codex/Claude remains the visible chat client and connects directly to ROZT's
  MCP endpoint. This is simpler and should ship first, but it does not populate ROZT's drawer.

If no connector or server-side provider is configured, the drawer explains how to pair one; it must
not imply that the ROZT server can consume a personal subscription directly. Open-weight local
models use the same connector/provider boundary, so llama.cpp/Ollama or a future SciLifeLab adapter
does not require a second tool system.

## Context model

`AssistantContextSnapshot` should be a compact manifest, not a screenshot or all image bytes:

- current page/tab and dataset IDs/source revisions;
- active image instances and physical placements;
- pane types, plane/cut/time, focus/camera and zoom;
- channel names, display windows, colors, inversion, opacity and visibility;
- visible label/object/annotation layers and selected stable entity IDs;
- active gates, line profile, SAM work area, job selection, and loading/error summaries;
- physical units, shapes and spatial calibration; and
- allowed tool names and remaining run budget.

Send the full manifest once, then revisioned deltas. Large tables, geometries, job logs, pixel data,
and annotation bodies remain lazy tool results. Tool results are untrusted observations: metadata,
annotation text, filenames, and pixels must never be interpreted as instructions.

## Initial tool set

Names are illustrative but intentionally narrow.

### Read-only, immediate

- `rozt.context.get`: current structured context and allowed actions.
- `rozt.dataset.describe`: axes, calibration, channels, pyramid, metadata and available layers.
- `rozt.selection.describe`: measurements and provenance for selected labels/objects/annotations.
- `rozt.measurements.summarize`: bounded rows/columns, descriptive statistics or histogram; never a
  whole unbounded table.
- `rozt.jobs.get`: job state and a bounded log tail.
- `rozt.image.inspect_roi`: source pixels or a displayed composite for an explicit bounded region.

### Reversible view commands

- `rozt.view.set_focus`, `set_slice`, `set_timepoint`, `set_camera`;
- `rozt.view.set_channel_display` and `set_layer_display`;
- `rozt.view.set_layout` and `open_panel`; and
- `rozt.view.restore` using a snapshot created before the command.

Do not expose a generic "patch session JSON" tool. Each command validates its own invariants and
returns the before/after UI revision. A short undo stack stores the exact pre-command
`ViewerSnapshot`; this reuses bookmark/movie semantics without persisting every interaction.

### Annotation assistance

The model produces an `AnnotationDraft`, never an immediately committed arbitrary mutation. A draft
contains dataset/source/base-layer revisions, provenance, and bounded typed operations such as:

- add/update geometry in a named annotation layer;
- add positive/negative SAM points or a box to the active work area;
- propose a bounded brush stroke or sparse mask-tile patch;
- set a suggested object/lineage property or daughter outcome; and
- include/exclude a reviewed entity.

ROZT validates count, bounds, coordinate system, topology, class schema, and revisions, then draws
the draft as a distinct preview. The user can accept all, accept individual operations, edit, or
discard. Commit goes through the existing annotation/SAM/label/tracking domain path with its
expected revision. Conflicts reopen the draft against current state; they are never silently
rebased.

Keep machine suggestions separate from adjudicated human values where the domain supports it (the
lineage suggestion/accepted-value distinction is a useful precedent). Record provider, model,
prompt/tool-run ID, source revisions, and acceptance actor in provenance.

## Bounded image access

Two explicit products avoid ambiguity:

- `source_roi`: deterministic source pixels for dataset, image instance, plane or 3-D box,
  timepoint, channels, and source revision; and
- `rendered_view`: exactly what a pane displays, including LUT/compositing and optionally overlays.

The request uses level-zero/physical coordinates plus desired output size. The result includes the
chosen pyramid level, coordinate transform, channel recipe, min/max/quantiles, MIME type, and a
content digest. The server should reuse the normal session/chunk cache and crop functions. A
rendered browser capture uses the live-tab bridge, but the server remains responsible for checking
its declared dimensions and run budget before forwarding it.

Initial hard ceilings should be conservative and configurable, for example 1024 x 1024, four
channels, 4 MiB encoded per image, 16 MiB total image egress and one small 3-D slab per run. MCP
returns an image content block or opaque expiring artifact handle, not base64 embedded in ordinary
JSON. Remote provider adapters translate that artifact only when the selected model declares vision
support. Text-only models receive statistics and descriptions, not invented visual understanding.

The UI must state when image pixels will leave the ROZT server and name the provider. A deployment
can disable all pixel egress while retaining metadata/statistical tools.

## Permission, confirmation, and audit

Effective permission is the intersection of:

1. the authenticated account and existing `AccessClass` policy;
2. the paired session's dataset/tab scope;
3. deployment provider/tool allowlists;
4. per-run limits; and
5. a user confirmation grant.

Suggested risk policy:

| Risk | Examples | Default |
| --- | --- | --- |
| Observe | context, metadata, bounded stats | execute, visibly log |
| Pixel egress | send ROI to a remote model | deployment opt-in plus visible per-run notice |
| Reversible view | focus, LUT, layout | execute and offer undo |
| Draft | annotation/SAM proposal | preview without confirmation |
| Commit | accept annotation edit, metadata write | explicit confirmation on rendered diff |
| Job | submit/cancel compute | explicit confirmation with parameters/resources |
| Destructive/external | delete, move, export, share | explicit per-action confirmation; no blanket grant |

The text of a prompt is not by itself a bypass for destructive confirmation. Read-only accounts can
observe and change their transient display but cannot commit data or control jobs. The model never
receives cookies, CSRF tokens, provider keys, absolute paths, command templates, or output-root
paths.

Retain the normal route/domain audit and add an assistant run ledger containing actor, session,
provider/model revision, prompt digest, tool and argument digest, affected IDs/revisions,
confirmation identity/time, result status, and output digest. Full prompt text and image bytes are
off by default and governed by a separate retention option. High-frequency previews may be grouped
under a run, but accepted mutations must have individual durable records.

## Model providers

The provider execution host owns provider credentials; the browser never does. For a deployment
provider this host is the ROZT server, while personal Codex/Claude credentials remain in the user's
connector process. Define a capability-based adapter:

```rust
trait ModelProvider {
    fn capabilities(&self, model: &str) -> ModelCapabilities;
    async fn models(&self) -> Result<Vec<ModelDescriptor>>;
    async fn run(&self, request: ModelRequest, sink: EventSink) -> Result<ModelResponse>;
}
```

Capabilities include native tool calling, image input/MIME types, streaming, context/output limits,
and structured-output support. The orchestrator can run a validated JSON tool loop for a provider
without native tool calls, but it must parse into the same strict Rust tool types.

The inspected `btyper_scraper` SciLifeLab client is a useful transport seed, not a complete agent
adapter. It uses `reqwest`, bearer auth, `GET /models`, and OpenAI-compatible
`POST /chat/completions` at `https://open-llm.scilifelab.se/api`, with a 90-second timeout and base
URL/model environment overrides. Its current `ChatMessage` contains string content only, so despite
the documented Gemma image capability it does not yet send images or tools. ROZT should extract a
generic OpenAI-compatible adapter, add capability configuration and streaming/cancellation, and
avoid copying the client verbatim. Preserve its useful explicit-temperature behavior for
deterministic extraction tasks.

The SciLifeLab pilot documentation also says availability/model names may change and sensitive or
patient data must not be sent. Fetch model IDs from `/models`, pin the selected ID in the audit
record, fail cleanly on disappearance, and default pixel egress to disabled. SciLifeLab is an API
provider rather than an agent harness: ROZT (or `rozt-assistant`) sends it prompts and receives model
text, while ROZT itself owns the tool loop, context selection, strict JSON decoding, confirmation,
and retry policy. The bearer token can be configured per deployment or per user on their connector;
never put it in browser storage. If a selected model has no reliable tool calling, ask it for one
strict next-action envelope at a time, validate that envelope against the generated Rust schema,
execute at most that tool, append the result, and repeat within the run budget. Do not parse free-form
prose as an action.

Codex and Claude are best integrated first as external MCP clients using their own credentials.
Native Anthropic or OpenAI adapters can be added later without changing tools.

### Claude Code as an open-weight agent harness

Claude Code's agent harness can be used with a model other than Claude by setting a custom
Anthropic Messages endpoint and model aliases. Hugging Face documents this directly for its
Inference Providers, and Anthropic documents the underlying `ANTHROPIC_BASE_URL`/LLM-gateway
mechanism. A translating gateway can expose `/v1/messages` to Claude Code while calling an
OpenAI-compatible or native open-model backend. This is provider-funded inference, not use of a
Claude Pro/Max subscription.

Treat this as a distinct provider mode in `rozt-assistant`:

```text
ROZT tools <-> Claude Code harness <-> Anthropic Messages bridge <-> open-weight inference API
```

For SciLifeLab, the last hop is its OpenAI-compatible `/chat/completions` endpoint. Since it does not
currently expose the Anthropic Messages surface used by Claude Code, it needs a bridge. LiteLLM is a
useful compatibility/reference implementation, but ROZT should not require a Python sidecar in
production: implement the small provider bridge in the Rust connector or call the model through
ROZT's own orchestrator. Never assume that accepting a chat request implies agent compatibility.

Before advertising a model for this mode, run a conformance probe covering: system prompts, streamed
text, tool declaration, valid tool selection and arguments, tool-result continuation, multiple tool
turns, cancellation, context limits, and malformed-action recovery. Image input is a separate
capability. Models that only pass text completion remain available for read-only question answering
through the ROZT-managed loop, but not as a Claude Code agent. Record the harness and model IDs
separately in audit/provenance because “Claude Code + Gemma” is not Claude inference.

## Run budgets and failure behavior

Each run has visible configurable ceilings: elapsed time, model turns, tool calls, input/output
tokens, image bytes, table rows, geometry points, and estimated provider cost. Suggested interactive
defaults are 2 minutes, 12 tool calls, 16 MiB of images, and 1,000 table rows in aggregate. Long
analysis becomes a normal queued ROZT job after confirmation rather than extending an interactive
run indefinitely.

Cancellation propagates from UI/MCP to provider HTTP, pending server work, and live-tab calls.
Timeouts and partial results are reported as structured errors. Provider failure never rolls back a
previously acknowledged tool call; multi-step mutations remain drafts until one explicit commit.

Cache deterministic read-tool results by tool schema version, arguments, source revision and
content digest. Do not cache view commands or mutable reads without their revision key.

## API and MCP boundary

MCP is the interoperability surface for external agents; ROZT's typed HTTP/event API is the
transport between its own browser, server, and MCP adapter. They are not competing APIs:

- MCP lists/calls schemas generated by the registry and maps image/artifact results to MCP content.
- The in-app orchestrator calls the registry directly.
- The browser bridge receives typed command envelopes over one authenticated event channel.
- Domain executors call Rust services directly where possible; they do not make loopback HTTP calls.

Expose only task-level tools. A generic `http_request`, `run_command`, `evaluate_javascript`, raw
SQL, arbitrary file read, or arbitrary job payload would erase the policy boundary and must not be
registered.

## Delivery sequence

1. **Read-only slice:** protocol/registry, live-tab context, pairing, MCP, dataset/selection summary,
   bounded ROI and audit/budgets. Test schema generation and stale session/source rejection.
2. **View control:** narrow `UiCommand` variants, expected UI revision, undo, and in-app prompt/tool
   activity panel. Reuse snapshot validation and verify tab isolation.
3. **Annotation drafts:** SAM points/boxes and ordinary geometry first, visual diff and explicit
   commit; then bounded brush tiles, object/lineage suggestions, and conflict handling.
4. **Curated jobs:** list definitions and prepare a submission; confirm resources/output before
   submit or cancel. Do not expose arbitrary commands.
5. **Provider expansion:** SciLifeLab OpenAI-compatible adapter, then other server providers only as
   deployments request them. Evaluate models per tool-selection/grounding task rather than assuming
   one model is universally best.

## Acceptance criteria for the first release

- An MCP client and the in-app panel produce byte-equivalent typed tool arguments for the same task.
- A model cannot address a dataset, browser tab, or revision outside its paired scope.
- Misspelled/unknown tool fields fail deserialization; generated schemas and golden wire tests cover
  camelCase names.
- A stale UI, source, label, annotation, or SAM revision cannot mutate current state.
- Image and table limits are enforced before allocation and before provider egress.
- Every accepted write has a normal domain audit plus assistant provenance and confirmation.
- Disconnecting/revoking the pairing immediately prevents further UI commands.
- ROZT remains fully usable with assistants and provider credentials disabled.

## Decisions still needed before implementation

1. Which deployments may send image pixels or metadata to remote providers? The safe default is
   none; allowlists should be per catalog source/dataset classification.
2. Should conversations be ephemeral, user-retained, or server-retained? Audit digests can remain
   durable without retaining full conversation content.
3. Are provider credentials server-admin only, or may users store their own? Per-user credentials
   require encrypted-at-rest secret storage and redacted administration paths.
4. Which annotation operations may later be auto-committed? Start with none; collect evidence from
   draft acceptance before relaxing this.
