# newvolim-assistant-protocol

Status: **parked contract package**.

This crate is the reviewed, provider-neutral schema proposed by
`docs/design/LLM_UI_ACCESS_DESIGN.md`. It is intentionally a workspace member so its contracts continue to
compile and its serialization tests remain live, but no ROZT application capability currently
installs or advertises it. A future assistant capability must depend on this crate explicitly and
add the corresponding server/UI capability registration before the protocol is considered active.

Keeping this status explicit prevents the mere presence of the crate from being mistaken for a
working assistant integration.
