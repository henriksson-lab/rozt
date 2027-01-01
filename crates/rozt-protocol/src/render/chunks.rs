use crate::{
    coordinates::{axis::Xyz, plane::OrthogonalPlane},
    render::stream::{RenderClientId, RenderStreamId},
    sources::authority::SourceIdentity,
};
use serde::{Deserialize, Serialize};

/// Admission contract shared by server validation and client batch planning.
pub const MAX_SOURCE_CHUNKS_PER_REQUEST: usize = 256;
pub const MAX_SOURCE_CHUNK_BYTES_PER_REQUEST: usize = 64 * 1024 * 1024;
/// Conservative framing charge used by both source chunk routes, not the scalar payload alone.
pub const SOURCE_CHUNK_BUDGET_HEADER_BYTES: usize = 16;
pub const SOURCE_CHUNK_BUDGET_RECORD_BYTES: usize = 8;

/// One immutable source-plane request shared by browser and server. Unknown fields are rejected:
/// cache identity fields may never be lost through a permissive JSON spelling mismatch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcePlaneChunksRequest {
    /// Monotonic generation within this browser view's plane stream. The server may stop a
    /// waiting older batch before decode when a newer generation has already arrived.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Pane/controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    /// Legacy/full-plane storage chunks. Exactly one of `chunks` and `regions` is non-empty.
    /// Keeping the full form preserves the compact normal-zoom path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<Xyz<u32>>,
    /// Fixed, storage-chunk-relative transport subtiles used only when a full chunk plane would
    /// substantially overfetch the visible high-zoom viewport. Offsets and extents are expressed
    /// in the requested plane's horizontal/vertical axes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<SourcePlaneChunkRegion>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourcePlaneChunkRegion {
    pub chunk: Xyz<u32>,
    pub offset_uv: [u32; 2],
    pub extent_uv: [u32; 2],
}

/// Immutable full-source chunk request used by the browser residency renderer.  This lives next
/// to the plane request so the server and WASM client cannot independently change its JSON field
/// spelling or optional identity semantics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneChunksRequest {
    /// Monotonic generation within this browser view's volume stream.
    pub batch_generation: u64,
    pub render_client: RenderClientId,
    /// Volume controller whose generations may supersede one another.
    pub render_stream: RenderStreamId,
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub chunks: Vec<Xyz<u32>>,
    /// The client accepts [`UNIFORM_CHUNK_MARKER`] records for chunks whose words are all equal
    /// (typically absent, fill-value chunks). Absent from older clients, which get full words.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact_uniform: bool,
}

/// In a `/chunks` reply to a `compactUniform` request, a chunk record that starts with this word
/// instead of a word count is `[marker, count, value]`: `count` copies of `value`. A real word
/// count never reaches it (replies are bounded far below 2^32 words).
pub const UNIFORM_CHUNK_MARKER: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SourceChunkScalar {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    F32 = 4,
}

impl SourceChunkScalar {
    pub const fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
}

impl TryFrom<u8> for SourceChunkScalar {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::U8),
            2 => Ok(Self::U16),
            3 => Ok(Self::U32),
            4 => Ok(Self::F32),
            _ => Err(format!("source chunk reply has unknown scalar tag {value}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceChunkValues {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    F32(Vec<f32>),
}

impl SourceChunkValues {
    pub fn len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::F32(values) => values.len(),
        }
    }

    pub fn byte_len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len() * 2,
            Self::U32(values) => values.len() * 4,
            Self::F32(values) => values.len() * 4,
        }
    }
}

pub fn encode_source_chunks_binary(
    scalar: SourceChunkScalar,
    chunks: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RZC1");
    bytes.extend_from_slice(&[scalar as u8, 0, 0, 0]);
    bytes.extend_from_slice(
        &u32::try_from(chunks.len())
            .map_err(|_| "too many source chunks for the wire")?
            .to_le_bytes(),
    );
    for chunk in chunks {
        if !chunk.len().is_multiple_of(scalar.bytes()) {
            return Err(format!(
                "source chunk has {} incomplete bytes for {scalar:?}",
                chunk.len()
            ));
        }
        let elements = u32::try_from(chunk.len() / scalar.bytes())
            .map_err(|_| "source chunk is too large for the wire")?;
        bytes.extend_from_slice(&elements.to_le_bytes());
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

pub fn decode_source_chunks_binary(
    bytes: &[u8],
    expected: usize,
) -> Result<Vec<SourceChunkValues>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RZC1" {
        return Err("source chunk reply has no RZC1 header".into());
    }
    if bytes[5..8] != [0, 0, 0] {
        return Err("source chunk reply uses unsupported header flags".into());
    }
    let scalar = SourceChunkScalar::try_from(bytes[4])?;
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count != expected {
        return Err(format!(
            "source chunk reply has {count} chunks, expected {expected}"
        ));
    }
    let mut at = 12;
    let mut chunks = Vec::with_capacity(count);
    for _ in 0..count {
        let count_bytes = bytes
            .get(at..at + 4)
            .ok_or("source chunk reply ended before an element count")?;
        let elements = u32::from_le_bytes(count_bytes.try_into().unwrap()) as usize;
        at += 4;
        let byte_count = elements
            .checked_mul(scalar.bytes())
            .ok_or("source chunk element count overflows")?;
        let body = bytes
            .get(at..at + byte_count)
            .ok_or("source chunk reply ended inside a chunk")?;
        let values = match scalar {
            SourceChunkScalar::U8 => SourceChunkValues::U8(body.to_vec()),
            SourceChunkScalar::U16 => SourceChunkValues::U16(
                body.chunks_exact(2)
                    .map(|value| u16::from_le_bytes([value[0], value[1]]))
                    .collect(),
            ),
            SourceChunkScalar::U32 => SourceChunkValues::U32(
                body.chunks_exact(4)
                    .map(|value| u32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
            SourceChunkScalar::F32 => SourceChunkValues::F32(
                body.chunks_exact(4)
                    .map(|value| f32::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            ),
        };
        chunks.push(values);
        at += byte_count;
    }
    if at != bytes.len() {
        return Err("source chunk reply has trailing bytes".into());
    }
    Ok(chunks)
}

/// Chunks (or crop regions) named by one content-addressed source-chunk `GET`. Small batches keep
/// URLs short and make a batch likely to recur verbatim across panes, instances and tabs.
pub const MAX_CONTENT_CHUNKS_PER_GET: usize = 64;

/// The URL token of a server source revision (`dataset-v{publication};{metadata revision}`), with
/// `;` replaced by `.`. The publication counter stays in the key: jobs may rewrite an array in
/// place without changing its metadata, and such a rewrite republishes the dataset (a new
/// counter), so immutable cached bytes can never outlive it. Counters are stable across server
/// restarts, so this still shares bytes across tabs and instances of one publication.
pub fn source_content_revision(source_revision: &str) -> String {
    source_revision.replace(';', ".")
}

/// Whether a content revision can appear verbatim in a URL path segment and is plausibly a digest
/// (e.g. `zarr-metadata-sha256:<hex>`): 1..=160 characters from `[A-Za-z0-9:._-]`.
pub fn is_content_revision_token(value: &str) -> bool {
    (1..=160).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'_' | b'-'))
}

/// Query of the content-addressed source-chunk route. Exactly one field is present. Chunks are
/// `x.y.z` joined by `_`; regions are `x.y.z.u.v.width.height` (plane-relative crop of the chunk)
/// joined by `_`. Entries are strictly ascending and numbers canonical (no sign or leading
/// zeros), so one chunk set has exactly one URL.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceContentChunksQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunks: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regions: Option<String>,
    /// Thick-slab projection, [`SourceSlabRange::token`]. Absent: the single cut slice. The
    /// named chunks stay the ones containing the cut; the server reads their neighbours along
    /// the cut axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slab: Option<String>,
}

/// A thick slab in source voxels of one pyramid level: `before` slices below the cut and
/// `after` above it (clamped to the array), reduced to one plane.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourceSlabRange {
    pub reduction: crate::SlabReduction,
    pub before: u32,
    pub after: u32,
}

impl SourceSlabRange {
    /// `reduction.before.after`, e.g. `max.12.12`.
    pub fn token(&self) -> String {
        format!("{}.{}.{}", self.reduction.token(), self.before, self.after)
    }

    pub fn parse(token: &str) -> Result<Self, String> {
        let mut parts = token.split('.');
        let reduction = parts
            .next()
            .and_then(crate::SlabReduction::from_token)
            .ok_or_else(|| format!("slab {token:?} needs max, mean or min"))?;
        let [before, after] = parse_canonical_numbers::<2>(&parts.collect::<Vec<_>>().join("."))?;
        let range = Self {
            reduction,
            before,
            after,
        };
        if range.is_single() {
            return Err("a slab must span more than one slice; omit it instead".into());
        }
        if before + after >= crate::MAX_PLANE_SLAB_SLICES {
            return Err(format!(
                "slab spans more than {} slices",
                crate::MAX_PLANE_SLAB_SLICES
            ));
        }
        Ok(range)
    }

    pub fn is_single(&self) -> bool {
        self.before == 0 && self.after == 0
    }
}

/// The parsed chunk list of a content-addressed request, in canonical (ascending) order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceContentChunkList {
    Chunks(Vec<Xyz<u32>>),
    Regions(Vec<SourcePlaneChunkRegion>),
}

fn region_order_key(region: &SourcePlaneChunkRegion) -> ([u32; 3], [u32; 2], [u32; 2]) {
    (region.chunk.0, region.offset_uv, region.extent_uv)
}

fn parse_canonical_numbers<const N: usize>(item: &str) -> Result<[u32; N], String> {
    let mut values = [0_u32; N];
    let mut parts = item.split('.');
    for value in &mut values {
        let part = parts
            .next()
            .ok_or_else(|| format!("chunk entry {item:?} needs {N} numbers"))?;
        let parsed = part
            .parse::<u32>()
            .map_err(|_| format!("chunk entry {item:?} has a non-numeric field"))?;
        if parsed.to_string() != part {
            return Err(format!("chunk entry {item:?} is not canonical"));
        }
        *value = parsed;
    }
    if parts.next().is_some() {
        return Err(format!("chunk entry {item:?} has more than {N} numbers"));
    }
    Ok(values)
}

impl SourceContentChunkList {
    pub fn len(&self) -> usize {
        match self {
            Self::Chunks(chunks) => chunks.len(),
            Self::Regions(regions) => regions.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The storage chunks in list order (a region names its chunk).
    pub fn chunk_coordinates(&self) -> Vec<Xyz<u32>> {
        match self {
            Self::Chunks(chunks) => chunks.clone(),
            Self::Regions(regions) => regions.iter().map(|region| region.chunk).collect(),
        }
    }

    /// Sort into the one canonical order the route accepts; duplicates are removed.
    pub fn canonicalize(&mut self) {
        match self {
            Self::Chunks(chunks) => {
                chunks.sort_unstable();
                chunks.dedup();
            }
            Self::Regions(regions) => {
                regions.sort_unstable_by_key(region_order_key);
                regions.dedup();
            }
        }
    }

    /// The query for this list. The list must already be canonical; see [`Self::canonicalize`].
    pub fn to_query(&self) -> SourceContentChunksQuery {
        match self {
            Self::Chunks(chunks) => SourceContentChunksQuery {
                chunks: Some(
                    chunks
                        .iter()
                        .map(|chunk| format!("{}.{}.{}", chunk.0[0], chunk.0[1], chunk.0[2]))
                        .collect::<Vec<_>>()
                        .join("_"),
                ),
                regions: None,
                slab: None,
            },
            Self::Regions(regions) => SourceContentChunksQuery {
                chunks: None,
                regions: Some(
                    regions
                        .iter()
                        .map(|region| {
                            format!(
                                "{}.{}.{}.{}.{}.{}.{}",
                                region.chunk.0[0],
                                region.chunk.0[1],
                                region.chunk.0[2],
                                region.offset_uv[0],
                                region.offset_uv[1],
                                region.extent_uv[0],
                                region.extent_uv[1]
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("_"),
                ),
                slab: None,
            },
        }
    }

    /// Parse and validate a query: exactly one list, 1..=[`MAX_CONTENT_CHUNKS_PER_GET`] entries,
    /// canonical numbers, strictly ascending entries, nonzero crop extents.
    pub fn from_query(query: &SourceContentChunksQuery) -> Result<Self, String> {
        let list = match (&query.chunks, &query.regions) {
            (Some(chunks), None) => Self::Chunks(
                chunks
                    .split('_')
                    .map(|item| parse_canonical_numbers::<3>(item).map(Xyz))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            (None, Some(regions)) => Self::Regions(
                regions
                    .split('_')
                    .map(|item| {
                        let [x, y, z, u, v, width, height] = parse_canonical_numbers::<7>(item)?;
                        if width == 0 || height == 0 {
                            return Err(format!("region {item:?} has an empty crop"));
                        }
                        Ok(SourcePlaneChunkRegion {
                            chunk: Xyz([x, y, z]),
                            offset_uv: [u, v],
                            extent_uv: [width, height],
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            ),
            _ => return Err("name exactly one of chunks or regions".into()),
        };
        if !(1..=MAX_CONTENT_CHUNKS_PER_GET).contains(&list.len()) {
            return Err(format!(
                "name 1..={MAX_CONTENT_CHUNKS_PER_GET} chunks per content request"
            ));
        }
        let ascending = match &list {
            Self::Chunks(chunks) => chunks.windows(2).all(|pair| pair[0] < pair[1]),
            Self::Regions(regions) => regions
                .windows(2)
                .all(|pair| region_order_key(&pair[0]) < region_order_key(&pair[1])),
        };
        if !ascending {
            return Err("content chunk entries must be strictly ascending".into());
        }
        Ok(list)
    }
}
