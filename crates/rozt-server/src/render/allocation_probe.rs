//! Opt-in allocation attribution for isolated release rendering benchmarks.
//!
//! Wall-clock phase telemetry answers where time went, but it cannot expose a cheap-looking phase
//! that creates garbage for later frames. With the `allocation-profiling` feature, the server uses
//! a counting wrapper around the system allocator and phase guards below assign allocation calls
//! and requested bytes to stable render phases. Ordinary builds compile the guards to no-ops.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
#[allow(dead_code)] // `Unattributed` is consumed only by the opt-in allocator build.
pub(crate) enum AllocationPhase {
    Unattributed = 0,
    ScenePrepare = 1,
    Plan = 2,
    OverlayPrepare = 3,
    Renderer = 4,
    Presentation = 5,
    Encode = 6,
}

impl AllocationPhase {
    #[cfg(feature = "allocation-profiling")]
    const COUNT: usize = 7;

    #[cfg(all(feature = "allocation-profiling", test))]
    const ALL: [Self; Self::COUNT] = [
        Self::Unattributed,
        Self::ScenePrepare,
        Self::Plan,
        Self::OverlayPrepare,
        Self::Renderer,
        Self::Presentation,
        Self::Encode,
    ];

    #[cfg(all(feature = "allocation-profiling", test))]
    const fn name(self) -> &'static str {
        match self {
            Self::Unattributed => "unattributed",
            Self::ScenePrepare => "scene-prepare",
            Self::Plan => "plan",
            Self::OverlayPrepare => "overlay-prepare",
            Self::Renderer => "renderer",
            Self::Presentation => "presentation",
            Self::Encode => "encode",
        }
    }
}

#[must_use]
pub(crate) struct AllocationPhaseGuard {
    #[cfg(feature = "allocation-profiling")]
    previous: u8,
}

impl AllocationPhaseGuard {
    #[inline]
    pub(crate) fn enter(phase: AllocationPhase) -> Self {
        #[cfg(feature = "allocation-profiling")]
        {
            let previous = CURRENT_PHASE.swap(phase as u8, Ordering::Relaxed);
            Self { previous }
        }
        #[cfg(not(feature = "allocation-profiling"))]
        {
            let _ = phase;
            Self {}
        }
    }
}

impl Drop for AllocationPhaseGuard {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "allocation-profiling")]
        CURRENT_PHASE.store(self.previous, Ordering::Relaxed);
    }
}

#[cfg(feature = "allocation-profiling")]
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicU64, AtomicU8, Ordering},
};

#[cfg(feature = "allocation-profiling")]
static CURRENT_PHASE: AtomicU8 = AtomicU8::new(AllocationPhase::Unattributed as u8);
#[cfg(feature = "allocation-profiling")]
static CALLS: [AtomicU64; AllocationPhase::COUNT] =
    [const { AtomicU64::new(0) }; AllocationPhase::COUNT];
#[cfg(feature = "allocation-profiling")]
static BYTES: [AtomicU64; AllocationPhase::COUNT] =
    [const { AtomicU64::new(0) }; AllocationPhase::COUNT];

#[cfg(feature = "allocation-profiling")]
struct ProfilingAllocator;

#[cfg(feature = "allocation-profiling")]
#[global_allocator]
static ALLOCATOR: ProfilingAllocator = ProfilingAllocator;

#[cfg(feature = "allocation-profiling")]
impl ProfilingAllocator {
    #[inline]
    fn record(bytes: usize) {
        let phase =
            usize::from(CURRENT_PHASE.load(Ordering::Relaxed)).min(AllocationPhase::COUNT - 1);
        CALLS[phase].fetch_add(1, Ordering::Relaxed);
        BYTES[phase].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

#[cfg(feature = "allocation-profiling")]
unsafe impl GlobalAlloc for ProfilingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::record(new_size);
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[cfg(all(feature = "allocation-profiling", test))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AllocationCount {
    pub(crate) calls: u64,
    pub(crate) bytes: u64,
}

#[cfg(all(feature = "allocation-profiling", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AllocationProfile {
    phases: [AllocationCount; AllocationPhase::COUNT],
}

#[cfg(all(feature = "allocation-profiling", test))]
impl AllocationProfile {
    pub(crate) fn snapshot() -> Self {
        Self {
            phases: std::array::from_fn(|index| AllocationCount {
                calls: CALLS[index].load(Ordering::Relaxed),
                bytes: BYTES[index].load(Ordering::Relaxed),
            }),
        }
    }

    pub(crate) fn since(self, earlier: Self) -> Self {
        Self {
            phases: std::array::from_fn(|index| AllocationCount {
                calls: self.phases[index]
                    .calls
                    .saturating_sub(earlier.phases[index].calls),
                bytes: self.phases[index]
                    .bytes
                    .saturating_sub(earlier.phases[index].bytes),
            }),
        }
    }

    pub(crate) fn phase(self, phase: AllocationPhase) -> AllocationCount {
        self.phases[phase as usize]
    }
}

#[cfg(all(feature = "allocation-profiling", test))]
impl std::fmt::Display for AllocationProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, phase) in AllocationPhase::ALL.into_iter().enumerate() {
            if index > 0 {
                formatter.write_str(", ")?;
            }
            let count = self.phase(phase);
            write!(
                formatter,
                "{}={} calls/{} bytes",
                phase.name(),
                count.calls,
                count.bytes
            )?;
        }
        Ok(())
    }
}
