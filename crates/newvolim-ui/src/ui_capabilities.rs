//! Stable, DOM-independent inventory of user-visible UI capabilities.
//!
//! This is metadata, not mutable UI state. Components adapt these typed entries to existing
//! stores and services; persisted layouts retain the stable id and version rather than a Rust
//! enum discriminant or a presentation label.

pub use newvolim_protocol::PersistedUiCapability;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WorkspacePageCapability {
    #[default]
    Datasets,
    Plates,
    Analysis,
    Jobs,
    Search,
    Dataset,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum RibbonCapability {
    #[default]
    View,
    Markers,
    Annotate,
    Landmarks,
    Deform,
    Fitting,
    VesselTrace,
    Sam,
    Tracking,
    Proofread,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PaneCapability {
    VolumeReview,
    VolumeGate,
    VolumeMovie,
    TwoDReview,
    TwoDGate,
    TwoDProfile,
    TwoDLineage,
    TwoDSeries,
    TwoDMovie,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ToolCapability {
    Pan,
    Select,
    Point,
    Rectangle,
    Ellipse,
    Polygon,
    FreehandRegion,
    Polyline,
    FreehandLine,
    Profile,
    SamArea,
    SamPositive,
    SamNegative,
    SamBox,
    SamPolygon,
    SamBrushAdd,
    SamBrushSubtract,
    SamBrushErase,
    SamCorrectionAdd,
    SamCorrectionRemove,
    SamCorrectionPick,
    LandmarkPlace,
    LandmarkSelect,
    LandmarkRelocate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolWorkspace {
    Global,
    Annotation,
    Landmark,
    Sam,
}

impl ToolCapability {
    pub(crate) fn label(self) -> &'static str {
        capability(UiCapability::Tool(self)).label
    }

    pub const fn is_sam_brush(self) -> bool {
        matches!(
            self,
            Self::SamBrushAdd
                | Self::SamBrushSubtract
                | Self::SamBrushErase
                | Self::SamCorrectionAdd
                | Self::SamCorrectionRemove
                | Self::SamCorrectionPick
        )
    }

    pub const fn is_sam(self) -> bool {
        matches!(self.workspace(), ToolWorkspace::Sam)
    }

    pub const fn workspace(self) -> ToolWorkspace {
        match self {
            Self::Pan | Self::Profile => ToolWorkspace::Global,
            Self::LandmarkPlace | Self::LandmarkSelect | Self::LandmarkRelocate => {
                ToolWorkspace::Landmark
            }
            Self::SamArea
            | Self::SamPositive
            | Self::SamNegative
            | Self::SamBox
            | Self::SamPolygon
            | Self::SamBrushAdd
            | Self::SamBrushSubtract
            | Self::SamBrushErase
            | Self::SamCorrectionAdd
            | Self::SamCorrectionRemove
            | Self::SamCorrectionPick => ToolWorkspace::Sam,
            Self::Select
            | Self::Point
            | Self::Rectangle
            | Self::Ellipse
            | Self::Polygon
            | Self::FreehandRegion
            | Self::Polyline
            | Self::FreehandLine => ToolWorkspace::Annotation,
        }
    }
}

impl PaneCapability {
    pub const fn layout_key(self) -> &'static str {
        match self {
            Self::VolumeReview => "grid",
            Self::VolumeGate => "volume-gate",
            Self::VolumeMovie => "volume-movie",
            Self::TwoDReview => "xy",
            Self::TwoDGate => "2d-gate",
            Self::TwoDProfile => "2d-profile",
            Self::TwoDLineage => "2d-lineage",
            Self::TwoDSeries => "2d-series",
            Self::TwoDMovie => "2d-movie",
        }
    }

    pub fn from_layout_key(key: &str) -> Option<Self> {
        Some(match key {
            "grid" => Self::VolumeReview,
            "volume-gate" => Self::VolumeGate,
            "volume-movie" => Self::VolumeMovie,
            "xy" => Self::TwoDReview,
            "2d-gate" => Self::TwoDGate,
            "2d-profile" => Self::TwoDProfile,
            "2d-lineage" => Self::TwoDLineage,
            "2d-series" => Self::TwoDSeries,
            "2d-movie" => Self::TwoDMovie,
            _ => return None,
        })
    }
}

pub use crate::job_form_capability::JobFormCapability;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OverlayCapability {
    Annotations,
    Landmarks,
    SamObjects,
    Labels,
    Measurements,
    Tracking,
    Movies,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UiCapability {
    WorkspacePage(WorkspacePageCapability),
    Ribbon(RibbonCapability),
    Pane(PaneCapability),
    Tool(ToolCapability),
    Overlay(OverlayCapability),
    JobForm(JobFormCapability),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UiCapabilityClass {
    WorkspacePage,
    Ribbon,
    Pane,
    Tool,
    Overlay,
    JobForm,
}

impl UiCapability {
    pub const fn class(self) -> UiCapabilityClass {
        match self {
            Self::WorkspacePage(_) => UiCapabilityClass::WorkspacePage,
            Self::Ribbon(_) => UiCapabilityClass::Ribbon,
            Self::Pane(_) => UiCapabilityClass::Pane,
            Self::Tool(_) => UiCapabilityClass::Tool,
            Self::Overlay(_) => UiCapabilityClass::Overlay,
            Self::JobForm(_) => UiCapabilityClass::JobForm,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiCapabilitySpec {
    pub id: &'static str,
    pub version: u16,
    pub order: u16,
    pub label: &'static str,
    pub capability: UiCapability,
    /// Server job definitions which make a job form available. Empty means a local-only form.
    pub job_definitions: &'static [&'static str],
    pub catalog_bulk_action: bool,
}

impl UiCapabilitySpec {
    /// Whether this presentation adapter was included in this browser build. Stable identity and
    /// persistence metadata remain available even when the adapter is absent.
    pub const fn compiled(&self) -> bool {
        compiled(self.capability)
    }
}

pub const fn compiled(value: UiCapability) -> bool {
    match value {
        UiCapability::WorkspacePage(
            WorkspacePageCapability::Datasets | WorkspacePageCapability::Dataset,
        )
        | UiCapability::Ribbon(RibbonCapability::View | RibbonCapability::Markers)
        | UiCapability::Tool(ToolCapability::Pan | ToolCapability::Select)
        | UiCapability::Pane(PaneCapability::VolumeReview | PaneCapability::TwoDReview) => true,
        UiCapability::WorkspacePage(WorkspacePageCapability::Plates) => {
            cfg!(feature = "ui-page-plates")
        }
        UiCapability::WorkspacePage(WorkspacePageCapability::Analysis) => {
            cfg!(feature = "ui-page-analysis")
        }
        UiCapability::WorkspacePage(WorkspacePageCapability::Jobs) => {
            cfg!(feature = "ui-page-jobs")
        }
        UiCapability::WorkspacePage(WorkspacePageCapability::Search) => {
            cfg!(feature = "ui-page-search")
        }
        UiCapability::Ribbon(RibbonCapability::Annotate) => cfg!(feature = "ui-ribbon-annotations"),
        UiCapability::Ribbon(RibbonCapability::Landmarks) => cfg!(feature = "ui-ribbon-landmarks"),
        UiCapability::Ribbon(RibbonCapability::Deform) => cfg!(feature = "ui-ribbon-deform"),
        UiCapability::Ribbon(RibbonCapability::Fitting) => cfg!(feature = "ui-ribbon-fitting"),
        UiCapability::Ribbon(RibbonCapability::VesselTrace) => cfg!(feature = "ui-ribbon-vessel"),
        UiCapability::Ribbon(RibbonCapability::Sam) => cfg!(feature = "ui-ribbon-sam"),
        UiCapability::Ribbon(RibbonCapability::Tracking) => cfg!(feature = "ui-ribbon-tracking"),
        UiCapability::Ribbon(RibbonCapability::Proofread) => cfg!(feature = "ui-ribbon-labels"),
        UiCapability::Pane(PaneCapability::VolumeGate | PaneCapability::TwoDGate) => {
            cfg!(feature = "ui-pane-gating")
        }
        UiCapability::Pane(PaneCapability::TwoDProfile) => cfg!(feature = "ui-pane-profile"),
        UiCapability::Pane(PaneCapability::TwoDLineage | PaneCapability::TwoDSeries) => {
            cfg!(feature = "ui-pane-tracking")
        }
        UiCapability::Pane(PaneCapability::VolumeMovie | PaneCapability::TwoDMovie) => {
            cfg!(feature = "ui-pane-movies")
        }
        UiCapability::Tool(ToolCapability::Profile) => cfg!(feature = "ui-pane-profile"),
        UiCapability::Tool(
            ToolCapability::Point
            | ToolCapability::Rectangle
            | ToolCapability::Ellipse
            | ToolCapability::Polygon
            | ToolCapability::FreehandRegion
            | ToolCapability::Polyline
            | ToolCapability::FreehandLine,
        ) => cfg!(feature = "ui-ribbon-annotations"),
        UiCapability::Tool(
            ToolCapability::SamArea
            | ToolCapability::SamPositive
            | ToolCapability::SamNegative
            | ToolCapability::SamBox
            | ToolCapability::SamPolygon
            | ToolCapability::SamBrushAdd
            | ToolCapability::SamBrushSubtract
            | ToolCapability::SamBrushErase
            | ToolCapability::SamCorrectionAdd
            | ToolCapability::SamCorrectionRemove
            | ToolCapability::SamCorrectionPick,
        ) => cfg!(feature = "ui-ribbon-sam"),
        UiCapability::Tool(
            ToolCapability::LandmarkPlace
            | ToolCapability::LandmarkSelect
            | ToolCapability::LandmarkRelocate,
        ) => cfg!(feature = "ui-ribbon-landmarks"),
        UiCapability::Overlay(OverlayCapability::Annotations) => {
            cfg!(feature = "ui-overlay-annotations")
        }
        UiCapability::Overlay(OverlayCapability::Landmarks) => {
            cfg!(feature = "ui-overlay-landmarks")
        }
        UiCapability::Overlay(OverlayCapability::SamObjects) => cfg!(feature = "ui-overlay-sam"),
        UiCapability::Overlay(OverlayCapability::Labels) => cfg!(feature = "ui-overlay-labels"),
        UiCapability::Overlay(OverlayCapability::Measurements) => {
            cfg!(feature = "ui-overlay-measurements")
        }
        UiCapability::Overlay(OverlayCapability::Tracking) => cfg!(feature = "ui-overlay-tracking"),
        UiCapability::Overlay(OverlayCapability::Movies) => cfg!(feature = "ui-overlay-movies"),
        UiCapability::JobForm(JobFormCapability::Convert) => cfg!(feature = "ui-job-convert"),
        UiCapability::JobForm(
            JobFormCapability::Sam | JobFormCapability::Cellpose | JobFormCapability::Stardist,
        ) => cfg!(feature = "ui-job-segmentation"),
        UiCapability::JobForm(
            JobFormCapability::Beads | JobFormCapability::Measure | JobFormCapability::Collection,
        ) => cfg!(feature = "ui-job-analysis"),
        UiCapability::JobForm(JobFormCapability::Register) => cfg!(feature = "ui-job-registration"),
        UiCapability::JobForm(
            JobFormCapability::Train | JobFormCapability::Models | JobFormCapability::Review,
        ) => cfg!(feature = "ui-job-models"),
    }
}

macro_rules! capability {
    ($id:literal, $order:literal, $label:literal, $value:expr) => {
        UiCapabilitySpec {
            id: $id,
            version: 1,
            order: $order,
            label: $label,
            capability: $value,
            job_definitions: &[],
            catalog_bulk_action: false,
        }
    };
    ($id:literal, $order:literal, $label:literal, $value:expr, $definitions:expr, $bulk:expr) => {
        UiCapabilitySpec {
            id: $id,
            version: 1,
            order: $order,
            label: $label,
            capability: $value,
            job_definitions: $definitions,
            catalog_bulk_action: $bulk,
        }
    };
}

/// The one canonical inventory. Slice order is presentation order and is guarded by tests.
pub static UI_CAPABILITIES: &[UiCapabilitySpec] = &[
    capability!(
        "page.datasets",
        100,
        "Images",
        UiCapability::WorkspacePage(WorkspacePageCapability::Datasets)
    ),
    capability!(
        "page.plates",
        110,
        "Plates",
        UiCapability::WorkspacePage(WorkspacePageCapability::Plates)
    ),
    capability!(
        "page.analysis",
        120,
        "Analysis",
        UiCapability::WorkspacePage(WorkspacePageCapability::Analysis)
    ),
    capability!(
        "page.jobs",
        130,
        "Jobs",
        UiCapability::WorkspacePage(WorkspacePageCapability::Jobs)
    ),
    capability!(
        "page.search",
        135,
        "Searches",
        UiCapability::WorkspacePage(WorkspacePageCapability::Search)
    ),
    capability!(
        "page.dataset",
        140,
        "Image",
        UiCapability::WorkspacePage(WorkspacePageCapability::Dataset)
    ),
    capability!(
        "ribbon.view",
        200,
        "View",
        UiCapability::Ribbon(RibbonCapability::View)
    ),
    capability!("ribbon.markers", 205, "Markers", UiCapability::Ribbon(RibbonCapability::Markers)),
    capability!(
        "ribbon.annotate",
        210,
        "Annotate",
        UiCapability::Ribbon(RibbonCapability::Annotate)
    ),
    capability!(
        "ribbon.landmarks",
        220,
        "Landmarks",
        UiCapability::Ribbon(RibbonCapability::Landmarks)
    ),
    capability!(
        "ribbon.deform",
        225,
        "Deform",
        UiCapability::Ribbon(RibbonCapability::Deform)
    ),
    capability!(
        "ribbon.fitting",
        227,
        "Fitting",
        UiCapability::Ribbon(RibbonCapability::Fitting)
    ),
    capability!(
        "ribbon.vessel-trace",
        230,
        "Vessel tracing",
        UiCapability::Ribbon(RibbonCapability::VesselTrace)
    ),
    capability!(
        "ribbon.sam",
        240,
        "SAM",
        UiCapability::Ribbon(RibbonCapability::Sam)
    ),
    capability!(
        "ribbon.tracking",
        250,
        "Tracking",
        UiCapability::Ribbon(RibbonCapability::Tracking)
    ),
    capability!(
        "ribbon.labels",
        260,
        "Labels",
        UiCapability::Ribbon(RibbonCapability::Proofread)
    ),
    capability!(
        "pane.volume-review",
        300,
        "2×2 review",
        UiCapability::Pane(PaneCapability::VolumeReview)
    ),
    capability!(
        "pane.volume-gate",
        310,
        "Volume + gate",
        UiCapability::Pane(PaneCapability::VolumeGate)
    ),
    capability!(
        "pane.volume-movie",
        320,
        "3D + movie",
        UiCapability::Pane(PaneCapability::VolumeMovie)
    ),
    capability!(
        "pane.2d-review",
        330,
        "XY",
        UiCapability::Pane(PaneCapability::TwoDReview)
    ),
    capability!(
        "pane.2d-gate",
        340,
        "XY + gate",
        UiCapability::Pane(PaneCapability::TwoDGate)
    ),
    capability!(
        "pane.2d-profile",
        350,
        "XY + profile",
        UiCapability::Pane(PaneCapability::TwoDProfile)
    ),
    capability!(
        "pane.2d-lineage",
        360,
        "XY + lineage",
        UiCapability::Pane(PaneCapability::TwoDLineage)
    ),
    capability!(
        "pane.2d-series",
        370,
        "XY + time series",
        UiCapability::Pane(PaneCapability::TwoDSeries)
    ),
    capability!(
        "pane.2d-movie",
        380,
        "XY + movie",
        UiCapability::Pane(PaneCapability::TwoDMovie)
    ),
    capability!(
        "tool.pan",
        400,
        "Pan",
        UiCapability::Tool(ToolCapability::Pan)
    ),
    capability!(
        "tool.select",
        410,
        "Select",
        UiCapability::Tool(ToolCapability::Select)
    ),
    capability!(
        "tool.point",
        420,
        "Point",
        UiCapability::Tool(ToolCapability::Point)
    ),
    capability!(
        "tool.rectangle",
        430,
        "Rectangle",
        UiCapability::Tool(ToolCapability::Rectangle)
    ),
    capability!(
        "tool.ellipse",
        440,
        "Ellipse",
        UiCapability::Tool(ToolCapability::Ellipse)
    ),
    capability!(
        "tool.polygon",
        450,
        "Polygon",
        UiCapability::Tool(ToolCapability::Polygon)
    ),
    capability!(
        "tool.freehand-region",
        460,
        "Freehand region",
        UiCapability::Tool(ToolCapability::FreehandRegion)
    ),
    capability!(
        "tool.polyline",
        470,
        "Polyline",
        UiCapability::Tool(ToolCapability::Polyline)
    ),
    capability!(
        "tool.freehand-line",
        480,
        "Freehand line",
        UiCapability::Tool(ToolCapability::FreehandLine)
    ),
    capability!(
        "tool.profile",
        490,
        "Line profile",
        UiCapability::Tool(ToolCapability::Profile)
    ),
    capability!(
        "tool.sam-area",
        500,
        "Draw SAM work area",
        UiCapability::Tool(ToolCapability::SamArea)
    ),
    capability!(
        "tool.sam-positive",
        510,
        "SAM positive point",
        UiCapability::Tool(ToolCapability::SamPositive)
    ),
    capability!(
        "tool.sam-negative",
        520,
        "SAM negative point",
        UiCapability::Tool(ToolCapability::SamNegative)
    ),
    capability!(
        "tool.sam-box",
        530,
        "SAM box",
        UiCapability::Tool(ToolCapability::SamBox)
    ),
    capability!(
        "tool.sam-polygon",
        540,
        "SAM polygon label",
        UiCapability::Tool(ToolCapability::SamPolygon)
    ),
    capability!(
        "tool.sam-brush-add",
        550,
        "SAM label brush add",
        UiCapability::Tool(ToolCapability::SamBrushAdd)
    ),
    capability!(
        "tool.sam-brush-subtract",
        560,
        "SAM label brush subtract",
        UiCapability::Tool(ToolCapability::SamBrushSubtract)
    ),
    capability!(
        "tool.sam-brush-erase",
        570,
        "SAM label brush erase",
        UiCapability::Tool(ToolCapability::SamBrushErase)
    ),
    capability!(
        "tool.sam-correction-add",
        580,
        "Paint label",
        UiCapability::Tool(ToolCapability::SamCorrectionAdd)
    ),
    capability!(
        "tool.sam-correction-remove",
        590,
        "Erase label",
        UiCapability::Tool(ToolCapability::SamCorrectionRemove)
    ),
    capability!(
        "tool.sam-correction-pick",
        600,
        "Pick and paint label",
        UiCapability::Tool(ToolCapability::SamCorrectionPick)
    ),
    capability!(
        "tool.landmark-place",
        610,
        "Place landmark",
        UiCapability::Tool(ToolCapability::LandmarkPlace)
    ),
    capability!(
        "tool.landmark-select",
        620,
        "Select landmark",
        UiCapability::Tool(ToolCapability::LandmarkSelect)
    ),
    capability!(
        "tool.landmark-relocate",
        630,
        "Relocate selected landmark",
        UiCapability::Tool(ToolCapability::LandmarkRelocate)
    ),
    capability!(
        "overlay.annotations",
        640,
        "Annotations",
        UiCapability::Overlay(OverlayCapability::Annotations)
    ),
    capability!(
        "overlay.landmarks",
        648,
        "Landmarks",
        UiCapability::Overlay(OverlayCapability::Landmarks)
    ),
    capability!(
        "overlay.sam",
        656,
        "SAM objects",
        UiCapability::Overlay(OverlayCapability::SamObjects)
    ),
    capability!(
        "overlay.labels",
        664,
        "Labels",
        UiCapability::Overlay(OverlayCapability::Labels)
    ),
    capability!(
        "overlay.measurements",
        672,
        "Objects and measurements",
        UiCapability::Overlay(OverlayCapability::Measurements)
    ),
    capability!(
        "overlay.tracking",
        680,
        "Tracking",
        UiCapability::Overlay(OverlayCapability::Tracking)
    ),
    capability!(
        "overlay.movies",
        688,
        "Movies",
        UiCapability::Overlay(OverlayCapability::Movies)
    ),
    capability!(
        "job-form.convert",
        700,
        "Upload and convert image",
        UiCapability::JobForm(JobFormCapability::Convert),
        crate::job_form_adapters::definition_ids(JobFormCapability::Convert),
        false
    ),
    capability!(
        "job-form.sam",
        710,
        "Whole-image SAM",
        UiCapability::JobForm(JobFormCapability::Sam),
        crate::job_form_adapters::definition_ids(JobFormCapability::Sam),
        false
    ),
    capability!(
        "job-form.cellpose",
        720,
        "Cellpose",
        UiCapability::JobForm(JobFormCapability::Cellpose),
        crate::job_form_adapters::definition_ids(JobFormCapability::Cellpose),
        false
    ),
    capability!(
        "job-form.stardist",
        730,
        "StarDist",
        UiCapability::JobForm(JobFormCapability::Stardist),
        crate::job_form_adapters::definition_ids(JobFormCapability::Stardist),
        false
    ),
    capability!(
        "job-form.beads",
        740,
        "Bead to epithelium distance",
        UiCapability::JobForm(JobFormCapability::Beads),
        crate::job_form_adapters::definition_ids(JobFormCapability::Beads),
        true
    ),
    capability!(
        "job-form.measure",
        750,
        "Measure label objects",
        UiCapability::JobForm(JobFormCapability::Measure),
        crate::job_form_adapters::definition_ids(JobFormCapability::Measure),
        true
    ),
    capability!(
        "job-form.register",
        760,
        "Register and merge rounds",
        UiCapability::JobForm(JobFormCapability::Register),
        crate::job_form_adapters::definition_ids(JobFormCapability::Register),
        true
    ),
    capability!(
        "job-form.collection",
        770,
        "Build cross-dataset analysis",
        UiCapability::JobForm(JobFormCapability::Collection),
        crate::job_form_adapters::definition_ids(JobFormCapability::Collection),
        false
    ),
    capability!(
        "job-form.train",
        780,
        "Train SAM decoder",
        UiCapability::JobForm(JobFormCapability::Train),
        crate::job_form_adapters::definition_ids(JobFormCapability::Train),
        false
    ),
    capability!(
        "job-form.models",
        790,
        "Models",
        UiCapability::JobForm(JobFormCapability::Models)
    ),
    capability!(
        "job-form.review",
        800,
        "Review queue",
        UiCapability::JobForm(JobFormCapability::Review)
    ),
];

pub fn capability(value: UiCapability) -> &'static UiCapabilitySpec {
    UI_CAPABILITIES
        .iter()
        .find(|entry| entry.capability == value)
        .expect("every typed UI capability is registered")
}

pub fn capabilities(class: UiCapabilityClass) -> impl Iterator<Item = &'static UiCapabilitySpec> {
    UI_CAPABILITIES
        .iter()
        .filter(move |entry| entry.capability.class() == class)
}

pub fn compiled_capabilities(
    class: UiCapabilityClass,
) -> impl Iterator<Item = &'static UiCapabilitySpec> {
    capabilities(class).filter(|entry| entry.compiled())
}

pub fn job_form_for_definition(definition_id: &str) -> Option<JobFormCapability> {
    crate::job_form_adapters::job_form_adapter_for_definition(definition_id)
        .filter(|adapter| capability(UiCapability::JobForm(adapter.capability)).compiled())
        .map(|adapter| adapter.capability)
}

pub fn job_form_for_key(key: &str) -> Option<JobFormCapability> {
    crate::job_form_adapters::job_form_adapter_for_key(key).map(|adapter| adapter.capability)
}

pub fn job_form_available<'a>(
    form: JobFormCapability,
    installed_job_definitions: impl IntoIterator<Item = &'a str>,
) -> bool {
    let entry = capability(UiCapability::JobForm(form));
    let adapter = crate::job_form_adapters::job_form_adapter(form);
    entry.compiled()
        && (adapter.definition_ids.is_empty()
            || installed_job_definitions
                .into_iter()
                .any(|id| adapter.definition_ids.contains(&id)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnavailableCapabilityReason {
    Unknown,
    VersionMismatch { available: u16 },
    NotCompiled,
    MissingServerDefinition,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CapabilityProjection {
    Available(&'static UiCapabilitySpec),
    Unavailable {
        persisted: PersistedUiCapability,
        reason: UnavailableCapabilityReason,
    },
}

pub fn project_persisted(persisted: PersistedUiCapability) -> CapabilityProjection {
    match UI_CAPABILITIES
        .iter()
        .find(|entry| entry.id == persisted.id)
    {
        Some(entry) if entry.version != persisted.version => CapabilityProjection::Unavailable {
            persisted,
            reason: UnavailableCapabilityReason::VersionMismatch {
                available: entry.version,
            },
        },
        Some(entry) if !entry.compiled() => CapabilityProjection::Unavailable {
            persisted,
            reason: UnavailableCapabilityReason::NotCompiled,
        },
        Some(entry) => CapabilityProjection::Available(entry),
        None => CapabilityProjection::Unavailable {
            persisted,
            reason: UnavailableCapabilityReason::Unknown,
        },
    }
}

pub fn project_persisted_with_server<'a>(
    persisted: PersistedUiCapability,
    installed_job_definitions: impl IntoIterator<Item = &'a str>,
) -> CapabilityProjection {
    let installed = installed_job_definitions
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    match project_persisted(persisted.clone()) {
        CapabilityProjection::Available(entry)
            if !entry.job_definitions.is_empty()
                && !entry
                    .job_definitions
                    .iter()
                    .any(|id| installed.contains(id)) =>
        {
            CapabilityProjection::Unavailable {
                persisted,
                reason: UnavailableCapabilityReason::MissingServerDefinition,
            }
        }
        projection => projection,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnavailableCapabilityCard {
    pub id: String,
    pub version: u16,
    pub settings: serde_json::Value,
    pub label: Option<&'static str>,
    pub reason: UnavailableCapabilityReason,
}

impl CapabilityProjection {
    pub fn unavailable_card(&self) -> Option<UnavailableCapabilityCard> {
        match self {
            Self::Available(_) => None,
            Self::Unavailable { persisted, reason } => Some(UnavailableCapabilityCard {
                id: persisted.id.clone(),
                version: persisted.version,
                settings: persisted.settings.clone(),
                label: UI_CAPABILITIES
                    .iter()
                    .find(|entry| entry.id == persisted.id)
                    .map(|entry| entry.label),
                reason: *reason,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_ids_versions_and_order_are_deterministic() {
        let mut ids = HashSet::new();
        let mut previous = 0;
        for entry in UI_CAPABILITIES {
            assert!(ids.insert(entry.id), "duplicate capability id {}", entry.id);
            assert!(entry.version > 0, "{} has no persistence version", entry.id);
            assert!(
                entry.order > previous,
                "registry order is not strict at {}",
                entry.id
            );
            previous = entry.order;
        }
    }

    #[test]
    fn compiled_registry_is_an_ordered_unique_subset() {
        let compiled = compiled_capabilities(UiCapabilityClass::JobForm).collect::<Vec<_>>();
        assert!(compiled
            .windows(2)
            .all(|pair| pair[0].order < pair[1].order));
        assert!(compiled.iter().all(|entry| entry.compiled()));
        assert_eq!(
            capability(UiCapability::WorkspacePage(WorkspacePageCapability::Plates)).compiled(),
            cfg!(feature = "ui-page-plates")
        );
    }

    #[test]
    fn state_dependent_ribbons_include_their_discovery_overlay() {
        assert!(
            !compiled(UiCapability::Ribbon(RibbonCapability::Proofread))
                || compiled(UiCapability::Overlay(OverlayCapability::Labels))
        );
        assert!(
            !compiled(UiCapability::Ribbon(RibbonCapability::Tracking))
                || compiled(UiCapability::Overlay(OverlayCapability::Tracking))
        );
    }

    #[test]
    fn pane_and_tool_adapters_are_total_and_round_trip() {
        let panes = [
            PaneCapability::VolumeReview,
            PaneCapability::VolumeGate,
            PaneCapability::VolumeMovie,
            PaneCapability::TwoDReview,
            PaneCapability::TwoDGate,
            PaneCapability::TwoDProfile,
            PaneCapability::TwoDLineage,
            PaneCapability::TwoDSeries,
            PaneCapability::TwoDMovie,
        ];
        for pane in panes {
            assert_eq!(
                PaneCapability::from_layout_key(pane.layout_key()),
                Some(pane)
            );
        }
        assert_eq!(PaneCapability::from_layout_key("unknown"), None);
        assert_eq!(
            ToolCapability::LandmarkPlace.workspace(),
            ToolWorkspace::Landmark
        );
        assert_eq!(ToolCapability::SamBrushAdd.workspace(), ToolWorkspace::Sam);
        assert_eq!(
            ToolCapability::Rectangle.workspace(),
            ToolWorkspace::Annotation
        );
        assert_eq!(ToolCapability::Pan.workspace(), ToolWorkspace::Global);
    }

    #[test]
    fn every_typed_variant_has_exactly_one_registry_entry() {
        let expected = [
            UiCapability::WorkspacePage(WorkspacePageCapability::Datasets),
            UiCapability::WorkspacePage(WorkspacePageCapability::Plates),
            UiCapability::WorkspacePage(WorkspacePageCapability::Analysis),
            UiCapability::WorkspacePage(WorkspacePageCapability::Jobs),
            UiCapability::WorkspacePage(WorkspacePageCapability::Search),
            UiCapability::WorkspacePage(WorkspacePageCapability::Dataset),
            UiCapability::Ribbon(RibbonCapability::View),
            UiCapability::Ribbon(RibbonCapability::Markers),
            UiCapability::Ribbon(RibbonCapability::Annotate),
            UiCapability::Ribbon(RibbonCapability::Landmarks),
            UiCapability::Ribbon(RibbonCapability::Deform),
            UiCapability::Ribbon(RibbonCapability::Fitting),
            UiCapability::Ribbon(RibbonCapability::VesselTrace),
            UiCapability::Ribbon(RibbonCapability::Sam),
            UiCapability::Ribbon(RibbonCapability::Tracking),
            UiCapability::Ribbon(RibbonCapability::Proofread),
            UiCapability::Pane(PaneCapability::VolumeReview),
            UiCapability::Pane(PaneCapability::VolumeGate),
            UiCapability::Pane(PaneCapability::VolumeMovie),
            UiCapability::Pane(PaneCapability::TwoDReview),
            UiCapability::Pane(PaneCapability::TwoDGate),
            UiCapability::Pane(PaneCapability::TwoDProfile),
            UiCapability::Pane(PaneCapability::TwoDLineage),
            UiCapability::Pane(PaneCapability::TwoDSeries),
            UiCapability::Pane(PaneCapability::TwoDMovie),
            UiCapability::Tool(ToolCapability::Pan),
            UiCapability::Tool(ToolCapability::Select),
            UiCapability::Tool(ToolCapability::Point),
            UiCapability::Tool(ToolCapability::Rectangle),
            UiCapability::Tool(ToolCapability::Ellipse),
            UiCapability::Tool(ToolCapability::Polygon),
            UiCapability::Tool(ToolCapability::FreehandRegion),
            UiCapability::Tool(ToolCapability::Polyline),
            UiCapability::Tool(ToolCapability::FreehandLine),
            UiCapability::Tool(ToolCapability::Profile),
            UiCapability::Tool(ToolCapability::SamArea),
            UiCapability::Tool(ToolCapability::SamPositive),
            UiCapability::Tool(ToolCapability::SamNegative),
            UiCapability::Tool(ToolCapability::SamBox),
            UiCapability::Tool(ToolCapability::SamPolygon),
            UiCapability::Tool(ToolCapability::SamBrushAdd),
            UiCapability::Tool(ToolCapability::SamBrushSubtract),
            UiCapability::Tool(ToolCapability::SamBrushErase),
            UiCapability::Tool(ToolCapability::SamCorrectionAdd),
            UiCapability::Tool(ToolCapability::SamCorrectionRemove),
            UiCapability::Tool(ToolCapability::SamCorrectionPick),
            UiCapability::Tool(ToolCapability::LandmarkPlace),
            UiCapability::Tool(ToolCapability::LandmarkSelect),
            UiCapability::Tool(ToolCapability::LandmarkRelocate),
            UiCapability::Overlay(OverlayCapability::Annotations),
            UiCapability::Overlay(OverlayCapability::Landmarks),
            UiCapability::Overlay(OverlayCapability::SamObjects),
            UiCapability::Overlay(OverlayCapability::Labels),
            UiCapability::Overlay(OverlayCapability::Measurements),
            UiCapability::Overlay(OverlayCapability::Tracking),
            UiCapability::Overlay(OverlayCapability::Movies),
            UiCapability::JobForm(JobFormCapability::Convert),
            UiCapability::JobForm(JobFormCapability::Sam),
            UiCapability::JobForm(JobFormCapability::Cellpose),
            UiCapability::JobForm(JobFormCapability::Stardist),
            UiCapability::JobForm(JobFormCapability::Beads),
            UiCapability::JobForm(JobFormCapability::Measure),
            UiCapability::JobForm(JobFormCapability::Register),
            UiCapability::JobForm(JobFormCapability::Collection),
            UiCapability::JobForm(JobFormCapability::Train),
            UiCapability::JobForm(JobFormCapability::Models),
            UiCapability::JobForm(JobFormCapability::Review),
        ]
        .into_iter()
        .collect::<HashSet<_>>();
        let actual = UI_CAPABILITIES
            .iter()
            .map(|entry| entry.capability)
            .collect::<HashSet<_>>();
        assert_eq!(actual, expected);
        assert_eq!(UI_CAPABILITIES.len(), expected.len());
    }

    #[test]
    fn removed_or_incompatible_persisted_capabilities_stay_explicit() {
        let unknown = PersistedUiCapability {
            id: "tool.removed".into(),
            version: 1,
            settings: serde_json::json!({"futureSetting": 17}),
        };
        assert!(matches!(
            project_persisted(unknown.clone()),
            CapabilityProjection::Unavailable {
                persisted,
                reason: UnavailableCapabilityReason::Unknown,
            } if persisted == unknown
        ));
        assert!(matches!(
            project_persisted(PersistedUiCapability {
                id: "tool.pan".into(),
                version: 99,
                settings: serde_json::Value::Null,
            }),
            CapabilityProjection::Unavailable {
                reason: UnavailableCapabilityReason::VersionMismatch { available: 1 },
                ..
            }
        ));
    }

    #[test]
    fn job_definition_mapping_and_catalog_parity_come_from_registry() {
        assert_eq!(
            job_form_for_definition("labels.measure"),
            cfg!(feature = "ui-job-analysis").then_some(JobFormCapability::Measure)
        );
        assert!(capability(UiCapability::JobForm(JobFormCapability::Measure)).catalog_bulk_action);
        assert_eq!(job_form_for_definition("inspect.dataset"), None);
    }

    #[test]
    fn server_job_intersection_keeps_unavailability_inspectable() {
        let persisted = PersistedUiCapability {
            id: "job-form.measure".into(),
            version: 1,
            settings: serde_json::Value::Null,
        };
        let projection = project_persisted_with_server(persisted, ["unrelated.job"]);
        if cfg!(feature = "ui-job-analysis") {
            assert!(matches!(
                projection,
                CapabilityProjection::Unavailable {
                    reason: UnavailableCapabilityReason::MissingServerDefinition,
                    ..
                }
            ));
        } else {
            assert!(matches!(
                projection,
                CapabilityProjection::Unavailable {
                    reason: UnavailableCapabilityReason::NotCompiled,
                    ..
                }
            ));
        }
        let card = projection
            .unavailable_card()
            .expect("unavailable projection remains data");
        assert_eq!(card.id, "job-form.measure");
        assert_eq!(card.label, Some("Measure label objects"));
    }
}
