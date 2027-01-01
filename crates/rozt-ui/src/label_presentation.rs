//! Leptos-free label-volume presentation policy.

/// The two clicks of the segment merge tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePick {
    First,
    Second(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Label3dMode {
    Hidden,
    Filled {
        shaded: bool,
    },
    Surface {
        exclude_volume_boundary: bool,
        shaded: bool,
    },
}

impl Label3dMode {
    pub fn visible(self) -> bool {
        self != Self::Hidden
    }
    pub fn surface_only(self) -> bool {
        matches!(self, Self::Surface { .. })
    }
    pub fn excludes_boundary(self) -> bool {
        matches!(
            self,
            Self::Surface {
                exclude_volume_boundary: true,
                ..
            }
        )
    }
    pub fn shaded(self) -> bool {
        match self {
            Self::Hidden => false,
            Self::Filled { shaded } | Self::Surface { shaded, .. } => shaded,
        }
    }
    pub fn with_shading(self, shaded: bool) -> Self {
        match self {
            Self::Hidden => Self::Hidden,
            Self::Filled { .. } => Self::Filled { shaded },
            Self::Surface {
                exclude_volume_boundary,
                ..
            } => Self::Surface {
                exclude_volume_boundary,
                shaded,
            },
        }
    }
    pub fn from_control(value: &str) -> Self {
        match value {
            "filled" => Self::Filled { shaded: true },
            "surface-edge" => Self::Surface {
                exclude_volume_boundary: false,
                shaded: true,
            },
            "surface-inner" => Self::Surface {
                exclude_volume_boundary: true,
                shaded: true,
            },
            _ => Self::Hidden,
        }
    }
}
