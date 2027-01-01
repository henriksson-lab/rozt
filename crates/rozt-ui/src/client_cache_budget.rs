//! Adaptive browser-memory ceilings for retained scientific resources.
//!
//! Browser APIs expose neither free system RAM nor free GPU memory. `navigator.deviceMemory` is
//! capped at 8 (GiB) and cannot tell a workstation from a phone, so Auto also reads the heap limit
//! the browser grants this page (`performance.memory.jsHeapSizeLimit`, Chromium): desktop
//! Chromium on a machine with plenty of RAM grants 4 GiB, phones and small machines far less.
//! Both large means a workstation and the Workstation profile (GiB-sized caches; the WebAssembly
//! heap holding the decoded and block caches is at most 4 GiB). Browsers that report neither
//! (Firefox, Safari) get the Workstation profile on a desktop (non-mobile user agent); a lost
//! WebGL context still halves the GPU ceiling there. Every value is a ceiling over
//! explicitly accounted resources, never an eager allocation. Runtime GPU pressure (a lost WebGL
//! context) lowers the GPU ceiling.
//!
//! Overrides: `?cache=low|balanced|large|workstation|auto` or `?cacheMiB=DECODED,BLOCK,GPU` in the
//! page URL (remembered in `localStorage` as `rozt.cacheProfile` / `rozt.cacheMiB`, because the
//! workspace route rewrites the URL), or those `localStorage` keys set directly.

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
    Workstation,
}

impl CacheProfile {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "low" | "low-memory" => Some(Self::Low),
            "balanced" => Some(Self::Balanced),
            "large" => Some(Self::Large),
            "workstation" | "huge" => Some(Self::Workstation),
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

/// A browser that grants a 3.5+ GiB heap on an 8+ GiB device is a workstation.
const WORKSTATION_HEAP_LIMIT_BYTES: f64 = 3.5 * 1024.0 * 1024.0 * 1024.0;

/// What the browser says about the machine. All `None`/`false` when unknown.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MemoryHints {
    pub device_memory_gib: Option<f64>,
    pub heap_limit_bytes: Option<f64>,
    /// A desktop user agent (not a phone or tablet).
    pub desktop: bool,
}

pub(crate) fn budgets_for(profile: CacheProfile, device_memory_gib: Option<f64>, heap_limit_bytes: Option<f64>) -> ClientCacheBudgets {
    budgets_for_hints(
        profile,
        MemoryHints { device_memory_gib, heap_limit_bytes, desktop: false },
    )
}

pub(crate) fn budgets_for_hints(profile: CacheProfile, hints: MemoryHints) -> ClientCacheBudgets {
    let MemoryHints { device_memory_gib, heap_limit_bytes, desktop } = hints;
    match profile {
        CacheProfile::Auto
            if device_memory_gib.is_some_and(|memory| memory >= 8.0)
                && heap_limit_bytes.is_some_and(|limit| limit >= WORKSTATION_HEAP_LIMIT_BYTES) =>
        {
            budgets_for(CacheProfile::Workstation, None, None)
        }
        CacheProfile::Auto if desktop && device_memory_gib.is_none() && heap_limit_bytes.is_none() => {
            budgets_for(CacheProfile::Workstation, None, None)
        }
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
        // Decoded tiles and source blocks share the (at most 4 GiB) WebAssembly heap: 2.5 GiB of
        // it here. GPU textures live outside it; a lost context halves that ceiling.
        CacheProfile::Workstation => ClientCacheBudgets {
            decoded_bytes: 1024 * MIB,
            gpu_bytes: 2048 * MIB,
            block_bytes: 1536 * MIB,
        },
    }
}

/// `DECODED,BLOCK,GPU` in MiB; each between 16 MiB and the 4 GiB WebAssembly heap (GPU: 16 GiB).
pub(crate) fn parse_explicit_mib(value: &str) -> Option<ClientCacheBudgets> {
    let parts = value
        .split(',')
        .map(|part| part.trim().parse::<usize>().ok())
        .collect::<Option<Vec<_>>>()?;
    let [decoded, block, gpu] = parts[..] else { return None };
    let heap = |mib: usize| (16..=3072).contains(&mib);
    (heap(decoded) && heap(block) && decoded + block <= 3072 && (16..=16384).contains(&gpu)).then(
        || ClientCacheBudgets {
            decoded_bytes: decoded * MIB,
            block_bytes: block * MIB,
            gpu_bytes: gpu * MIB,
        },
    )
}

/// The URL override (remembered in `localStorage`, since the workspace route drops unknown URL
/// parameters) or the stored one.
#[cfg(target_arch = "wasm32")]
fn configured_override(url_key: &str, storage_key: &str) -> Option<String> {
    let window = web_sys::window()?;
    let storage = window.local_storage().ok().flatten();
    let from_url = window.location().search().ok().and_then(|search| {
        search
            .trim_start_matches('?')
            .split('&')
            .filter_map(|part| part.split_once('='))
            .find(|(key, _)| *key == url_key)
            .and_then(|(_, value)| js_sys::decode_uri_component(value).ok())
            .map(String::from)
    });
    if let (Some(value), Some(storage)) = (&from_url, &storage) {
        if value.is_empty() || value == "auto" {
            let _ = storage.remove_item(storage_key);
        } else {
            let _ = storage.set_item(storage_key, value);
        }
    }
    from_url.or_else(|| storage?.get_item(storage_key).ok().flatten())
}

#[cfg(target_arch = "wasm32")]
fn desktop_user_agent() -> bool {
    web_sys::window()
        .and_then(|window| js_sys::Reflect::get(window.as_ref(), &"navigator".into()).ok())
        .and_then(|navigator| js_sys::Reflect::get(&navigator, &"userAgent".into()).ok())
        .and_then(|agent| agent.as_string())
        .is_some_and(|agent| {
            !["Mobi", "Android", "iPhone", "iPad", "iPod"].iter().any(|marker| agent.contains(marker))
        })
}

/// `performance.memory.jsHeapSizeLimit` (Chromium only).
#[cfg(target_arch = "wasm32")]
fn heap_limit_bytes() -> Option<f64> {
    let window = web_sys::window()?;
    let performance = js_sys::Reflect::get(window.as_ref(), &"performance".into()).ok()?;
    let memory = js_sys::Reflect::get(&performance, &"memory".into()).ok()?;
    js_sys::Reflect::get(&memory, &"jsHeapSizeLimit".into())
        .ok()?
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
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

/// The page's budgets, decided once (overrides, then the measured profile).
#[cfg(target_arch = "wasm32")]
pub(crate) fn initial_client_cache_budgets() -> ClientCacheBudgets {
    thread_local! {
        static BUDGETS: ClientCacheBudgets = {
            let explicit = configured_override("cacheMiB", "rozt.cacheMiB")
                .as_deref()
                .and_then(parse_explicit_mib);
            explicit.unwrap_or_else(|| {
                let profile = configured_override("cache", "rozt.cacheProfile")
                    .as_deref()
                    .and_then(CacheProfile::parse)
                    .unwrap_or(CacheProfile::Auto);
                budgets_for_hints(
                    profile,
                    MemoryHints {
                        device_memory_gib: device_memory_gib(),
                        heap_limit_bytes: heap_limit_bytes(),
                        desktop: desktop_user_agent(),
                    },
                )
            })
        };
    }
    BUDGETS.with(|budgets| *budgets)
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
            budgets_for(CacheProfile::Auto, Some(1.0), None).decoded_bytes,
            192 * MIB
        );
        assert_eq!(
            budgets_for(CacheProfile::Auto, None, None).decoded_bytes,
            512 * MIB
        );
    }

    #[test]
    fn auto_retains_more_on_workstations() {
        let workstation = budgets_for(CacheProfile::Auto, Some(8.0), None);
        assert_eq!(workstation.decoded_bytes, 768 * MIB);
        assert_eq!(workstation.gpu_bytes, 256 * MIB);
        assert_eq!(workstation.block_bytes, 768 * MIB);
        assert_eq!(budgets_for(CacheProfile::Large, None, None).block_bytes, 768 * MIB);
    }

    #[test]
    fn explicit_profile_does_not_depend_on_browser_hint() {
        assert_eq!(
            budgets_for(CacheProfile::Low, Some(32.0), None),
            budgets_for(CacheProfile::Low, None, None)
        );
    }

    #[test]
    fn auto_uses_workstation_caches_when_the_browser_grants_a_large_heap() {
        let gib = 1024.0 * 1024.0 * 1024.0;
        let workstation = budgets_for(CacheProfile::Auto, Some(8.0), Some(4.0 * gib));
        assert_eq!(workstation, budgets_for(CacheProfile::Workstation, None, None));
        assert!(workstation.block_bytes + workstation.decoded_bytes <= 3 * 1024 * MIB);
        // A phone or small machine reports a smaller heap limit; deviceMemory alone is not enough.
        assert_eq!(
            budgets_for(CacheProfile::Auto, Some(8.0), Some(2.0 * gib)),
            budgets_for(CacheProfile::Auto, Some(8.0), None)
        );
        assert_eq!(
            budgets_for(CacheProfile::Auto, Some(4.0), Some(4.0 * gib)),
            budgets_for(CacheProfile::Auto, Some(4.0), None)
        );
    }

    #[test]
    fn explicit_mib_override_is_validated() {
        assert_eq!(
            parse_explicit_mib("1024, 1536,4096"),
            Some(ClientCacheBudgets {
                decoded_bytes: 1024 * MIB,
                block_bytes: 1536 * MIB,
                gpu_bytes: 4096 * MIB,
            })
        );
        assert_eq!(parse_explicit_mib("2048,2048,1024"), None);
        assert_eq!(parse_explicit_mib("8,512,512"), None);
        assert_eq!(parse_explicit_mib("512,512"), None);
        assert_eq!(parse_explicit_mib("a,b,c"), None);
    }

    #[test]
    fn unknown_desktop_browsers_get_workstation_caches() {
        let firefox = MemoryHints { device_memory_gib: None, heap_limit_bytes: None, desktop: true };
        assert_eq!(
            budgets_for_hints(CacheProfile::Auto, firefox),
            budgets_for(CacheProfile::Workstation, None, None)
        );
        let phone = MemoryHints { desktop: false, ..firefox };
        assert_eq!(budgets_for_hints(CacheProfile::Auto, phone), budgets_for(CacheProfile::Auto, None, None));
        assert_eq!(budgets_for_hints(CacheProfile::Low, firefox), budgets_for(CacheProfile::Low, None, None));
    }
}
