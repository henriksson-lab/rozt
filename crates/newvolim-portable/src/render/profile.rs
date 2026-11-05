//! Opt-in host phase timing for the existing portable route. No GPU synchronization.
use std::{sync::OnceLock, time::Instant};
pub(crate) struct Span {
    name: &'static str,
    size: [u32; 2],
    start: Option<Instant>,
}
impl Span {
    pub(crate) fn new(name: &'static str, width: u32, height: u32) -> Self {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| std::env::var_os("ROZT_PROFILE_PORTABLE").is_some());
        Self {
            name,
            size: [width, height],
            start: enabled.then(Instant::now),
        }
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            eprintln!(
                "rozt-portable-phase name={} width={} height={} elapsed_ms={:.3}",
                self.name,
                self.size[0],
                self.size[1],
                start.elapsed().as_secs_f64() * 1000.
            );
        }
    }
}
