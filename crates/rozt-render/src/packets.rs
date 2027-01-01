use crate::contracts::{FrameProgress, RenderGeneration, RenderRequest, RenderTarget};
use std::{collections::HashMap, fmt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameDescriptor {
    pub generation: RenderGeneration,
    pub target: RenderTarget,
    pub progress: FrameProgress,
}

/// Coalesces input while preserving work already admitted to a non-cancellable renderer.
///
/// This is the Stage-2 boundary form of cancellation: a camera fling can replace queued work,
/// but an already-dispatched palace task remains a valid low-priority cache producer. A later
/// palace-native generation check can use the same [`RenderGeneration`] value.
#[derive(Clone, Debug, Default)]
pub struct RenderAdmission {
    in_flight: Option<RenderRequest>,
    pending: Option<RenderRequest>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    Start(RenderRequest),
    Queued { replaced: Option<RenderGeneration> },
}

impl RenderAdmission {
    pub fn submit(&mut self, request: RenderRequest) -> Admission {
        if self.in_flight.is_none() {
            self.in_flight = Some(request);
            Admission::Start(request)
        } else {
            let replaced = self.pending.replace(request).map(|old| old.generation);
            Admission::Queued { replaced }
        }
    }

    /// Marks the active request complete. A stale or duplicate completion has no scheduling
    /// effect. Returns the newest queued request, if any, which becomes active atomically.
    pub fn complete(&mut self, generation: RenderGeneration) -> Option<RenderRequest> {
        if self.in_flight.map(|request| request.generation) != Some(generation) {
            return None;
        }
        self.in_flight = self.pending.take();
        self.in_flight
    }

    pub fn in_flight(&self) -> Option<RenderRequest> {
        self.in_flight
    }

    pub fn pending(&self) -> Option<RenderRequest> {
        self.pending
    }
}

/// Identity of one out-of-core brick. A pyramid level alone is deliberately insufficient: a
/// timepoint and channel may have entirely different content at the same brick coordinate.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BrickKey {
    pub timepoint: u32,
    pub channel: u32,
    pub level: u32,
    pub xyz: [u32; 3],
}

/// A portable location in the first wgpu brick-pool representation. The top bits select one of
/// four statically-bound storage pages; the low twenty bits are a word offset within that page.
/// It is intentionally not a Vulkan device address.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BrickLocation(u32);

impl BrickLocation {
    const OFFSET_BITS: u32 = 20;
    pub(crate) const OFFSET_MASK: u32 = (1 << Self::OFFSET_BITS) - 1;
    const MAX_PAGES: u32 = 4;

    pub(crate) fn new(page: u32, offset_words: u32) -> Self {
        debug_assert!(page < Self::MAX_PAGES);
        debug_assert!(offset_words <= Self::OFFSET_MASK);
        Self((page << Self::OFFSET_BITS) | offset_words)
    }

    pub fn packed(self) -> u32 {
        self.0
    }

    pub fn page(self) -> u32 {
        self.0 >> Self::OFFSET_BITS
    }

    pub fn offset_words(self) -> u32 {
        self.0 & Self::OFFSET_MASK
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResidentBrick {
    slot: u32,
    last_used: u64,
    pinned: bool,
}

/// Fixed-capacity, portable residency state for a statically-bound wgpu page pool.
///
/// The GPU backend owns the byte upload itself. This type owns only the deterministic mapping and
/// eviction decision, so it can be shared by native and browser callers and tested without an
/// adapter. Coarse bricks may be pinned, guaranteeing that a refinement miss always has a
/// resident fallback.
#[derive(Clone, Debug)]
pub struct BrickPool {
    page_count: u32,
    slots_per_page: u32,
    words_per_slot: u32,
    slots: Vec<Option<BrickKey>>,
    resident: HashMap<BrickKey, ResidentBrick>,
    clock: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrickResidency {
    Hit(BrickLocation),
    Loaded {
        location: BrickLocation,
        evicted: Option<BrickKey>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrickPoolError {
    InvalidPageCount(u32),
    InvalidSlotsPerPage(u32),
    InvalidWordsPerSlot(u32),
    SlotFootprintDoesNotFitPortableLocation {
        slots_per_page: u32,
        words_per_slot: u32,
    },
    AllSlotsPinned,
}

impl fmt::Display for BrickPoolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPageCount(count) => write!(
                formatter,
                "portable brick pool requires 1..={} statically-bound pages, got {count}",
                BrickLocation::MAX_PAGES
            ),
            Self::InvalidSlotsPerPage(count) => {
                write!(
                    formatter,
                    "brick pool requires at least one slot per page, got {count}"
                )
            }
            Self::InvalidWordsPerSlot(count) => {
                write!(
                    formatter,
                    "brick pool requires at least one word per slot, got {count}"
                )
            }
            Self::SlotFootprintDoesNotFitPortableLocation {
                slots_per_page,
                words_per_slot,
            } => write!(
                formatter,
                "{slots_per_page} slots of {words_per_slot} words exceed the portable 20-bit page offset"
            ),
            Self::AllSlotsPinned => write!(
                formatter,
                "brick pool cannot evict because every slot is pinned"
            ),
        }
    }
}

impl std::error::Error for BrickPoolError {}

impl BrickPool {
    /// Create a pool whose slots occupy one word. This is useful for page-table tests; a real
    /// voxel-brick backend should call [`Self::with_slot_words`] with its brick payload size.
    pub fn new(page_count: u32, slots_per_page: u32) -> Result<Self, BrickPoolError> {
        Self::with_slot_words(page_count, slots_per_page, 1)
    }

    /// Create a pool with a fixed word footprint for every slot. The packed location points to
    /// the first word of a slot, never merely to its ordinal, so it can be supplied directly to
    /// a shader page-table lookup.
    pub fn with_slot_words(
        page_count: u32,
        slots_per_page: u32,
        words_per_slot: u32,
    ) -> Result<Self, BrickPoolError> {
        if !(1..=BrickLocation::MAX_PAGES).contains(&page_count) {
            return Err(BrickPoolError::InvalidPageCount(page_count));
        }
        if slots_per_page == 0 {
            return Err(BrickPoolError::InvalidSlotsPerPage(slots_per_page));
        }
        if words_per_slot == 0 {
            return Err(BrickPoolError::InvalidWordsPerSlot(words_per_slot));
        }
        if u64::from(slots_per_page) * u64::from(words_per_slot)
            > u64::from(BrickLocation::OFFSET_MASK) + 1
        {
            return Err(BrickPoolError::SlotFootprintDoesNotFitPortableLocation {
                slots_per_page,
                words_per_slot,
            });
        }
        let capacity = page_count.checked_mul(slots_per_page).expect(
            "four portable pages and a 20-bit offset always fit a usize on supported targets",
        );
        Ok(Self {
            page_count,
            slots_per_page,
            words_per_slot,
            slots: vec![None; capacity as usize],
            resident: HashMap::new(),
            clock: 0,
        })
    }

    pub fn capacity(&self) -> u32 {
        self.page_count * self.slots_per_page
    }

    pub fn words_per_slot(&self) -> u32 {
        self.words_per_slot
    }

    pub fn resident_location(&self, key: BrickKey) -> Option<BrickLocation> {
        self.resident
            .get(&key)
            .map(|resident| self.location(resident.slot))
    }

    pub fn is_pinned(&self, key: BrickKey) -> bool {
        self.resident
            .get(&key)
            .is_some_and(|resident| resident.pinned)
    }

    /// Mark a brick used by a draw. This affects LRU order only; it does not invent a missing
    /// brick or modify its pin state.
    pub fn touch(&mut self, key: BrickKey) -> Option<BrickLocation> {
        self.clock = self.clock.wrapping_add(1);
        let slot = self.resident.get_mut(&key).map(|resident| {
            resident.last_used = self.clock;
            resident.slot
        })?;
        Some(self.location(slot))
    }

    pub fn reside(&mut self, key: BrickKey) -> Result<BrickResidency, BrickPoolError> {
        self.reside_inner(key, false)
    }

    /// Install a permanently resident coarse fallback. Re-submitting a normal brick as pinned
    /// upgrades it in place, which lets callers lock the coarsest pyramid after initial loading.
    pub fn reside_pinned(&mut self, key: BrickKey) -> Result<BrickResidency, BrickPoolError> {
        self.reside_inner(key, true)
    }

    fn reside_inner(
        &mut self,
        key: BrickKey,
        pinned: bool,
    ) -> Result<BrickResidency, BrickPoolError> {
        self.clock = self.clock.wrapping_add(1);
        if let Some(resident) = self.resident.get_mut(&key) {
            resident.last_used = self.clock;
            resident.pinned |= pinned;
            let slot = resident.slot;
            return Ok(BrickResidency::Hit(self.location(slot)));
        }

        let (slot, evicted) = if let Some(slot) = self.slots.iter().position(Option::is_none) {
            (slot as u32, None)
        } else {
            let (evicted_key, evicted) = self
                .resident
                .iter()
                .filter(|(_, resident)| !resident.pinned)
                .min_by_key(|(_, resident)| resident.last_used)
                .map(|(key, resident)| (*key, *resident))
                .ok_or(BrickPoolError::AllSlotsPinned)?;
            self.resident.remove(&evicted_key);
            self.slots[evicted.slot as usize] = None;
            (evicted.slot, Some(evicted_key))
        };
        debug_assert!(self.slots[slot as usize].is_none());
        self.slots[slot as usize] = Some(key);
        self.resident.insert(
            key,
            ResidentBrick {
                slot,
                last_used: self.clock,
                pinned,
            },
        );
        Ok(BrickResidency::Loaded {
            location: self.location(slot),
            evicted,
        })
    }

    fn location(&self, slot: u32) -> BrickLocation {
        BrickLocation::new(
            slot / self.slots_per_page,
            (slot % self.slots_per_page) * self.words_per_slot,
        )
    }
}
