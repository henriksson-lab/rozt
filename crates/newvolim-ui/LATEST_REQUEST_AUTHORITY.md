# Latest-request admission inventory

`LatestRequestAuthority<K>` is the small, headless primitive for one precise rule: one semantic
key owns a request slot, a newer claim cancels and supersedes the old claim, and stale completions
must not mutate state. The key is typed and remains independent of URLs or serialized payloads.

## Consolidated owners

- `app/core/request_authority.rs`: browser requests add `AbortController` transport cancellation
  around the headless authority. Both the typed claim and browser abort signal must remain current.
- `app/application/session/requests.rs`: connection keys retain the origin; auth and catalogue keys
  retain their connection generation. A reconnect cancels both subordinate slots.
- `app/services/job_store.rs`: selected-job detail/diagnostics retain the job ID, while model
  mutation has one explicitly unkeyed `()` slot. A server-authority reset cancels both.
- Tracking lineage jumps, metadata, catalog, surface, vessel, plate-statistics, analysis-inspector,
  instance-overlay, and image-group controllers already use the browser request authority and thus
  inherit the same admission rule.

## Deliberate non-migrations

- `ResourceLifecycle` and `request_store`: requested, presenting, refining, and failed are durable
  resource phases. Latest-only admission cannot represent their legal transitions.
- `ResourceCache` and plane loading: fetch claims have shared waiters, pin guards, takeover,
  admission budgets, and retry semantics. Cancelling one latest UI request must not revoke a shared
  cache claim.
- Render, raw-plane, and presentation stores: generations coordinate decode batches, progressive
  presentation, socket ownership, and visible fallback frames. They are resource state machines,
  not replaceable requests.
- Measurement gating: its generation coordinates a scheduled debounce phase, an optional browser
  abort controller, editor loading state, and feature invalidation. It should only migrate if that
  scheduler becomes a separate owner; flattening it now would lose transitions.
- Tracking trail and series generations: several concurrent planes/series are admitted and reduced
  independently, rather than sharing one latest-only slot.
- Dataset-tab/workspace authority: semantic owner tokens and dirty/publication lifecycles outlive an
  individual request. They remain the enclosing check around latest-request admission.

The headless tests in `latest_request.rs` cover stale keys, same-key takeover, explicit cancellation,
and terminal completion. Its ownership guard also prevents the richer owners above from silently
being flattened into this primitive.
