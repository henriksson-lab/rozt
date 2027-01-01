//! Stable identity shared by job-form adapters and the compiled UI capability catalog.

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JobFormCapability {
    Convert,
    Sam,
    Cellpose,
    Stardist,
    Beads,
    Measure,
    Register,
    Collection,
    Train,
    Models,
    Review,
}

impl JobFormCapability {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Convert => "convert",
            Self::Sam => "sam",
            Self::Cellpose => "cellpose",
            Self::Stardist => "stardist",
            Self::Beads => "beads",
            Self::Measure => "measure",
            Self::Register => "register",
            Self::Collection => "collection",
            Self::Train => "train",
            Self::Models => "models",
            Self::Review => "review",
        }
    }
}
