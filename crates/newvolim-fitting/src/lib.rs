//! Generic fitting document (`rozt.fitting/1`), shared by ROZT and the producers that publish it.
//!
//! A *fitting* is one fitting / registration attempt and its current data: which image layers take part
//! ([`Member`]), named sets of placements for them ([`Arrangement`]: the current best, alternatives, an overview
//! layout, poses saved by a user), sets of point-to-point links anchored to the layers ([`LinkSet`]: evidence,
//! landmark pairs, matches, tracks), a pointer to the search that produced it ([`SearchRef`]) with per-question
//! pointers to the arrangements that show each alternative ([`QuestionLink`]), and free metadata.
//!
//! Nothing here is specific to one kind of fitting. A viewer shows the arrangements and links and lets the user save
//! new arrangements; it never interprets scores or categories beyond styling and filtering them.
//!
//! Layers are referenced through members: a link endpoint or a placement names a member id, and the viewer resolves
//! the member to a loaded layer by `instanceId` (when given and present) or else by `datasetId`.
//!
//! - [`api`]: request and response types of the viewer's HTTP API;
//! - [`schema`]: JSON Schema of the document.

pub mod api;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

/// Schema identifier of the current major version.
pub const SCHEMA: &str = "rozt.fitting/1";

/// Limits checked by [`Fitting::validate`].
pub mod limits {
    pub const MAX_MEMBERS: usize = 4096;
    pub const MAX_ARRANGEMENTS: usize = 1024;
    pub const MAX_LINK_SETS: usize = 64;
    pub const MAX_LINKS_PER_SET: usize = 200_000;
    pub const MAX_LINKS_TOTAL: usize = 400_000;
    pub const MAX_QUESTIONS: usize = 4096;
    pub const MAX_ID_LEN: usize = 128;
    pub const MAX_TEXT_LEN: usize = 4096;
}

/// A fitting / registration attempt and its current data. The container is published whole
/// (`PUT /v1/fittings/{id}`) or in parts (one arrangement or one link set); every write produces a new revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Fitting {
    /// `rozt.fitting/1`.
    #[serde(default = "default_schema")]
    pub schema: String,
    /// Short ID: letters, digits, `-`, `_`, `.` (at most 128).
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// Assigned by the server; ignored on write (use `expectedRevision` to guard against lost updates).
    #[serde(default)]
    pub revision: u64,
    /// Unix milliseconds, assigned by the server.
    #[serde(default)]
    pub updated_at_ms: u64,
    /// The layers that take part.
    #[serde(default)]
    pub members: Vec<Member>,
    /// Named placement sets.
    #[serde(default)]
    pub arrangements: Vec<Arrangement>,
    /// Point-to-point links between members.
    #[serde(default)]
    pub link_sets: Vec<LinkSet>,
    /// The search job this fitting belongs to (a `search-status/1` source of the viewer's Searches page).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchRef>,
    /// Per-question pointers to arrangements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<QuestionLink>,
    /// A view to open the fitting in: a shared-view token (`sv_...`) or a viewer URL/query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Free metadata (e.g. the producing run id and catalog key).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
}

fn default_schema() -> String {
    SCHEMA.to_owned()
}

/// One layer (image instance) taking part in a fitting.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    /// ID used by placements and link endpoints.
    pub id: String,
    /// Catalogue dataset ID of the layer's image.
    pub dataset_id: String,
    /// Image instance ID in a view (`primary` for a view's reference image). When absent or not present in the
    /// open view, the first layer showing `datasetId` is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Free role, e.g. `fixed`, `moving`, `piece`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Group key (e.g. a row of an overview layout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Order within the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<f64>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
}

/// Rigid placement with the same JSON shape and meaning as a ROZT image instance placement: the proper placement
/// applied after the layer's own calibration (layer physical frame to the shared physical frame), in the shared
/// frame's unit.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[serde(default = "identity_quaternion")]
    pub rotation_xyzw: [f64; 4],
    #[serde(default)]
    pub translation_xyz: [f64; 3],
}

fn identity_quaternion() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

impl Placement {
    pub const IDENTITY: Self = Self { rotation_xyzw: [0.0, 0.0, 0.0, 1.0], translation_xyz: [0.0; 3] };

    fn validate(&self) -> Result<(), String> {
        if self.rotation_xyzw.iter().chain(&self.translation_xyz).any(|v| !v.is_finite()) {
            return Err("placement values must be finite".into());
        }
        let norm = self.rotation_xyzw.iter().map(|v| v * v).sum::<f64>().sqrt();
        if (norm - 1.0).abs() > 1e-3 {
            return Err(format!("placement rotation must be a unit quaternion (norm {norm})"));
        }
        Ok(())
    }
}

/// Who wrote an arrangement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Author {
    /// The external producer (search, registration, tracking).
    #[default]
    Producer,
    /// A user in the viewer (e.g. a hand pose saved from the Fitting ribbon).
    User,
}

/// A named set of placements, one per member.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Arrangement {
    /// May be omitted when written by `PUT .../arrangements/{id}`.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    /// Free kind, e.g. `best`, `alternative`, `overview`, `user`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default)]
    pub author: Author,
    /// Optional score of the whole arrangement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Members not listed keep their placement when the arrangement is applied.
    #[serde(default)]
    pub placements: Vec<MemberPlacement>,
    /// Unix milliseconds, assigned by the server when the arrangement is written.
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemberPlacement {
    pub member: String,
    pub placement: Placement,
    /// Show or hide the layer; absent keeps its visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}

/// Coordinate frame of link endpoints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum LinkFrame {
    /// The layer's own NGFF physical coordinates (x, y, z), before its placement: level-0 voxel index `i` has its
    /// centre at `translation + i * scale`, in the layer's unit. The frame of `bspline_displacement_v1` fields.
    #[default]
    Physical,
    /// Level-0 voxel indices (x, y, z) of the layer, voxel centres at integers.
    Voxel,
}

/// Display hints for one category of a link set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// sRGB colour; absent: a colour derived from the ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    /// Draw dashed (e.g. candidates only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dashed: bool,
    /// Hidden until the user shows it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// A set of links between points on members.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LinkSet {
    /// May be omitted when written by `PUT .../link-sets/{id}`.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub frame: LinkFrame,
    /// What the score means, e.g. `p` or `confidence`; higher is stronger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_label: Option<String>,
    /// Range for colour and width ramps; absent: the range of the scores present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_range: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<Category>,
    #[serde(default)]
    pub links: Vec<Link>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
}

/// One link: two endpoints, each a point in one member's own coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    /// Short ID, unique within the set (e.g. `E17`); users quote it to the producer.
    pub id: String,
    pub a: Endpoint,
    pub b: Endpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Category or state, e.g. `confident`, `candidate`, `rejected`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Longer label shown on pick, e.g. `E17 6a-7a p=0.62`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub member: String,
    /// x, y, z in the set's [`LinkFrame`].
    pub point: [f64; 3],
}

/// The `search-status/1` source (as registered with the viewer's Searches page) and optionally the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchRef {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// Pointers from one question of the search to arrangements.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionLink {
    /// Question ID in the search status document.
    pub question: String,
    /// Arrangement showing the question's situation as a whole, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrangement: Option<String>,
    #[serde(default)]
    pub alternatives: Vec<AlternativeLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AlternativeLink {
    /// Alternative ID of the question.
    pub alternative: String,
    pub arrangement: String,
}

/// IDs: 1..=128 of letters, digits, `-`, `_`, `.`, `:`; not `.` or `..`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= limits::MAX_ID_LEN
        && id != "."
        && id != ".."
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// IDs safe as file names (no `:`), for fittings themselves.
pub fn valid_fitting_id(id: &str) -> bool {
    valid_id(id) && !id.contains(':')
}

fn check_id(kind: &str, id: &str) -> Result<(), String> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(format!("invalid {kind} id {id:?} (letters, digits, - _ . :, at most 128)"))
    }
}

fn check_text(kind: &str, text: &str) -> Result<(), String> {
    if text.len() > limits::MAX_TEXT_LEN {
        Err(format!("{kind} exceeds {} bytes", limits::MAX_TEXT_LEN))
    } else {
        Ok(())
    }
}

fn unique<'a>(kind: &str, ids: impl Iterator<Item = &'a str>) -> Result<HashSet<&'a str>, String> {
    let mut seen = HashSet::new();
    for id in ids {
        check_id(kind, id)?;
        if !seen.insert(id) {
            return Err(format!("duplicate {kind} id {id:?}"));
        }
    }
    Ok(seen)
}

impl Arrangement {
    /// Checks the arrangement on its own and that it names only `members`.
    pub fn validate(&self, members: &HashSet<&str>) -> Result<(), String> {
        check_id("arrangement", &self.id)?;
        check_text("arrangement label", &self.label)?;
        check_text("arrangement kind", &self.kind)?;
        if self.score.is_some_and(|s| !s.is_finite()) {
            return Err(format!("arrangement {}: score must be finite", self.id));
        }
        let mut seen = HashSet::new();
        for p in &self.placements {
            if !members.contains(p.member.as_str()) {
                return Err(format!("arrangement {}: unknown member {:?}", self.id, p.member));
            }
            if !seen.insert(p.member.as_str()) {
                return Err(format!("arrangement {}: member {:?} placed twice", self.id, p.member));
            }
            p.placement.validate().map_err(|e| format!("arrangement {} member {}: {e}", self.id, p.member))?;
        }
        Ok(())
    }
}

impl LinkSet {
    /// Checks the set on its own and that it names only `members`.
    pub fn validate(&self, members: &HashSet<&str>) -> Result<(), String> {
        check_id("link set", &self.id)?;
        check_text("link set label", &self.label)?;
        if self.links.len() > limits::MAX_LINKS_PER_SET {
            return Err(format!("link set {}: more than {} links", self.id, limits::MAX_LINKS_PER_SET));
        }
        if let Some([lo, hi]) = self.score_range {
            if !(lo.is_finite() && hi.is_finite() && lo < hi) {
                return Err(format!("link set {}: scoreRange must be finite and increasing", self.id));
            }
        }
        unique("category", self.categories.iter().map(|c| c.id.as_str()))?;
        let mut seen = HashSet::with_capacity(self.links.len());
        for link in &self.links {
            if !valid_id(&link.id) {
                return Err(format!("link set {}: invalid link id {:?}", self.id, link.id));
            }
            if !seen.insert(link.id.as_str()) {
                return Err(format!("link set {}: duplicate link id {:?}", self.id, link.id));
            }
            for end in [&link.a, &link.b] {
                if !members.contains(end.member.as_str()) {
                    return Err(format!("link {} of set {}: unknown member {:?}", link.id, self.id, end.member));
                }
                if end.point.iter().any(|v| !v.is_finite()) {
                    return Err(format!("link {} of set {}: endpoint must be finite", link.id, self.id));
                }
            }
            if link.score.is_some_and(|s| !s.is_finite()) {
                return Err(format!("link {} of set {}: score must be finite", link.id, self.id));
            }
            if link.category.len() > limits::MAX_ID_LEN || link.label.as_ref().is_some_and(|l| l.len() > 1024) {
                return Err(format!("link {} of set {}: category or label too long", link.id, self.id));
            }
        }
        Ok(())
    }
}

impl Fitting {
    /// Rejects documents of an unknown major version, invalid IDs, dangling member/arrangement references,
    /// non-finite numbers and documents over the [`limits`].
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err(format!("unsupported fitting schema {:?} (this reader understands {SCHEMA})", self.schema));
        }
        if !valid_fitting_id(&self.id) {
            return Err(format!("invalid fitting id {:?} (letters, digits, - _ ., at most 128)", self.id));
        }
        check_text("title", &self.title)?;
        if self.members.len() > limits::MAX_MEMBERS
            || self.arrangements.len() > limits::MAX_ARRANGEMENTS
            || self.link_sets.len() > limits::MAX_LINK_SETS
            || self.questions.len() > limits::MAX_QUESTIONS
        {
            return Err("fitting exceeds the member, arrangement, link set or question limit".into());
        }
        if self.link_sets.iter().map(|s| s.links.len()).sum::<usize>() > limits::MAX_LINKS_TOTAL {
            return Err(format!("fitting has more than {} links", limits::MAX_LINKS_TOTAL));
        }
        let members = unique("member", self.members.iter().map(|m| m.id.as_str()))?;
        for m in &self.members {
            if m.dataset_id.trim().is_empty() || m.dataset_id.len() > limits::MAX_TEXT_LEN {
                return Err(format!("member {}: datasetId is required", m.id));
            }
            if m.order.is_some_and(|o| !o.is_finite()) {
                return Err(format!("member {}: order must be finite", m.id));
            }
        }
        let arrangements = unique("arrangement", self.arrangements.iter().map(|a| a.id.as_str()))?;
        for a in &self.arrangements {
            a.validate(&members)?;
        }
        unique("link set", self.link_sets.iter().map(|s| s.id.as_str()))?;
        for s in &self.link_sets {
            s.validate(&members)?;
        }
        if let Some(search) = &self.search {
            check_id("search source", &search.source)?;
        }
        for q in &self.questions {
            check_text("question id", &q.question)?;
            for arrangement in q.arrangement.iter().chain(q.alternatives.iter().map(|a| &a.arrangement)) {
                if !arrangements.contains(arrangement.as_str()) {
                    return Err(format!("question {}: unknown arrangement {arrangement:?}", q.question));
                }
            }
        }
        Ok(())
    }

    pub fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }

    pub fn member_ids(&self) -> HashSet<&str> {
        self.members.iter().map(|m| m.id.as_str()).collect()
    }

    pub fn summary(&self) -> api::FittingSummary {
        let mut datasets: Vec<String> = self.members.iter().map(|m| m.dataset_id.clone()).collect();
        datasets.sort();
        datasets.dedup();
        api::FittingSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            revision: self.revision,
            updated_at_ms: self.updated_at_ms,
            datasets,
            members: self.members.len(),
            arrangements: self
                .arrangements
                .iter()
                .map(|a| api::ArrangementSummary {
                    id: a.id.clone(),
                    label: a.label.clone(),
                    kind: a.kind.clone(),
                    author: a.author,
                })
                .collect(),
            link_sets: self
                .link_sets
                .iter()
                .map(|s| api::LinkSetSummary { id: s.id.clone(), label: s.label.clone(), links: s.links.len() })
                .collect(),
            search: self.search.clone(),
            questions: self.questions.clone(),
            view: self.view.clone(),
        }
    }
}

/// JSON Schema documents for the wire types, with sorted object keys.
pub mod schema {
    use serde_json::{Map, Value};

    fn sorted(v: Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut entries: Vec<(String, Value)> = m.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect::<Map<_, _>>())
            }
            Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
            other => other,
        }
    }

    /// JSON Schema of [`crate::Fitting`] (`rozt.fitting/1`).
    pub fn fitting() -> Value {
        sorted(serde_json::to_value(schemars::schema_for!(crate::Fitting)).expect("schema serialises"))
    }
}
