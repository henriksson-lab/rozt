//! Render stream identity, lifecycle, and request intent contracts.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VolumeRenderIntent {
    Interactive,
    #[default]
    Settled,
    Final,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RenderStreamId(pub u64);

impl RenderStreamId {
    pub const VOLUME: Self = Self(0);

    pub const fn is_default(value: &Self) -> bool {
        value.0 == 0
    }

    pub const fn pane(pane: u8) -> Self {
        Self(pane as u64 + 1)
    }

    pub const fn workspace_pane(workspace_token: u64, pane: u8) -> Self {
        Self((workspace_token << 9) | pane as u64 + 1)
    }

    pub const fn workspace_volume(workspace_token: u64) -> Self {
        Self((workspace_token << 9) | 0x1ff)
    }

    pub const fn analysis_pane(pane: u8) -> Self {
        Self((1_u64 << 63) | pane as u64 + 1)
    }

    pub const fn workspace_retirement_token(self) -> Option<u64> {
        if self.0 & (1_u64 << 63) == 0 && self.0 & 0x1ff == 0x1ff {
            Some(self.0 >> 9)
        } else {
            None
        }
    }

    pub const fn belongs_to_workspace(self, workspace_token: u64) -> bool {
        self.0 & (1_u64 << 63) == 0 && self.0 >> 9 == workspace_token
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct RenderClientId(std::num::NonZeroU64);

impl RenderClientId {
    pub const fn new(value: std::num::NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderStreamRetireQuery {
    pub render_client: RenderClientId,
    pub render_stream: RenderStreamId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_generation: Option<u64>,
}
