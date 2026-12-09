//! Adaptive browser-memory ceilings for retained scientific resources.
//!
//! Browser APIs expose neither free system RAM nor free GPU memory. Device memory is therefore a
//! coarse starting hint only. Every value here is a ceiling over explicitly accounted resources,
//! never an eager allocation. Runtime GPU pressure can lower the process-wide ceiling.

#[cfg(target_arch = "wasm32")]
use std::cell::Cell;

const MIB: usize = 1024 * 1024;
const MIN_GPU_BYTES: usize = 32 * MIB;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CacheProfile {
    Auto,
    Low,
    Balanced,
    Large,
}

impl CacheProfile {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "low" | "low-memory" => Some(Self::Low),
            "balanced" => Some(Self::Balanced),
            "large" => Some(Self::Large),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClientCacheBudgets {
    /// Image fragments and label tiles compete within this aggregate decoded-byte ceiling.
    pub(crate) decoded_bytes: usize,
    pub(crate) gpu_bytes: usize,
    /// Raw source chunks (u32 words) shared by browser 3D and warped 2D boxes. Warped boxes are
    /// cropped from these chunks, so a view whose displaced instances need more chunks than fit
    /// here re-fetches on every pass however large `decoded_bytes` is.
    pub(crate) block_bytes: usize,
}

pub(crate) fn budgets_for(
    profile: CacheProfile,
    device_memory_gib: Option<f64>,
) -> ClientCacheBudgets {
    match profile {
        CacheProfile::Auto => match device_memory_gib {
            Some(memory) if memory <= 2.0 => ClientCacheBudgets {
                decoded_bytes: 192 * MIB,
                gpu_bytes: 64 * MIB,
                block_bytes: 128 * MIB,
            },
            Some(memory) if memory >= 8.0 => ClientCacheBudgets {
                // `deviceMemory` cannot distinguish an 8 GiB workstation from a high-end phone.
                // Keep Auto below the explicit Large profile so such phones retain headroom.
                decoded_bytes: 768 * MIB,
                gpu_bytes: 256 * MIB,
                // Rotated layers in a 2D pane sample whole source blocks (2 MiB each at a
                // 128x128x32 level-0 chunk). A whole-organ view of 21 rotated discs needs ~90
                // stored level-0 blocks per oblique pane (~360 MiB for XZ plus YZ), which filled
                // a 384 MiB cache and evicted the other pane's blocks on every pass.
                block_bytes: 768 * MIB,
            },
            _ => ClientCacheBudgets {
                decoded_bytes: 512 * MIB,
                gpu_bytes: 128 * MIB,
                block_bytes: 256 * MIB,
            },
        },
        CacheProfile::Low => ClientCacheBudgets {
            decoded_bytes: 192 * MIB,
            gpu_bytes: 64 * MIB,
            block_bytes: 128 * MIB,
        },
        CacheProfile::Balanced => ClientCacheBudgets {
            decoded_bytes: 512 * MIB,
            gpu_bytes: 128 * MIB,
            block_bytes: 256 * MIB,
        },
        // This remains well below the WebAssembly 32-bit address-space ceiling while retaining
        // substantially more revisitable image data on an 8+ GiB workstation.
        CacheProfile::Large => ClientCacheBudgets {
            decoded_bytes: 1024 * MIB,
            gpu_bytes: 384 * MIB,
            block_bytes: 768 * MIB,
        },
    }
}

#[cfg(target_arch = "wasm32")]
fn configured_profile() -> CacheProfile {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("rozt.cacheProfile").ok().flatten())
        .as_deref()
        .and_then(CacheProfile::parse)
        .unwrap_or(CacheProfile::Auto)
}

#[cfg(target_arch = "wasm32")]
fn device_memory_gib() -> Option<f64> {
    let window = web_sys::window()?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &"navigator".into()).ok()?;
    js_sys::Reflect::get(&navigator, &"deviceMemory".into())
        .ok()?
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn initial_client_cache_budgets() -> ClientCacheBudgets {
    budgets_for(configured_profile(), device_memory_gib())
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static GPU_BUDGET_BYTES: Cell<usize> = Cell::new(initial_client_cache_budgets().gpu_bytes);
}

/// Words of the shared raw-chunk (block) cache for this page's profile.
#[cfg(target_arch = "wasm32")]
pub(crate) fn block_cache_words() -> usize {
    initial_client_cache_budgets().block_bytes / 4
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn gpu_budget_bytes() -> usize {
    GPU_BUDGET_BYTES.with(Cell::get)
}

/// A lost context is the only portable hard signal that the browser/GPU rejected our resource
/// footprint. Back off geometrically; a reload re-evaluates the device/profile ceiling.
#[cfg(target_arch = "wasm32")]
pub(crate) fn report_gpu_pressure() -> usize {
    GPU_BUDGET_BYTES.with(|budget| {
        let reduced = (budget.get() / 2).max(MIN_GPU_BYTES);
        budget.set(reduced);
        reduced
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_is_conservative_on_small_or_unknown_devices() {
        assert_eq!(
            budgets_for(CacheProfile::Auto, Some(1.0)).decoded_bytes,
            192 * MIB
        );
        assert_eq!(
            budgets_for(CacheProfile::Auto, None).decoded_bytes,
            512 * MIB
        );
    }

    #[test]
    fn auto_retains_more_on_workstations() {
        let workstation = budgets_for(CacheProfile::Auto, Some(8.0));
        assert_eq!(workstation.decoded_bytes, 768 * MIB);
        assert_eq!(workstation.gpu_bytes, 256 * MIB);
        assert_eq!(workstation.block_bytes, 768 * MIB);
        assert_eq!(budgets_for(CacheProfile::Large, None).block_bytes, 768 * MIB);
    }

    #[test]
    fn explicit_profile_does_not_depend_on_browser_hint() {
        assert_eq!(
            budgets_for(CacheProfile::Low, Some(32.0)),
            budgets_for(CacheProfile::Low, None)
        );
    }
}
