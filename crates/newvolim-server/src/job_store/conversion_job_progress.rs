// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone)]
pub(super) struct ConversionJobProgress {
    pub(super) store: JobStore,
    pub(super) id: String,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) last_persisted_at_ms: Arc<AtomicU64>,
}

impl img2omezarr::convert::progress::ProgressSink for ConversionJobProgress {
    fn series_started(&self, series: usize, levels: usize, chunks: usize) {
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            0,
            chunks.max(1) as u64,
            &format!("Converting series {series} across {levels} pyramid levels"),
        );
    }

    fn chunk_finished(&self, series: usize, level: usize, done: usize, total: usize) {
        let now = now_ms();
        let last = self.last_persisted_at_ms.load(Ordering::Relaxed);
        if done < total && now.saturating_sub(last) < 250 {
            return;
        }
        if done < total
            && self
                .last_persisted_at_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        self.last_persisted_at_ms.store(now, Ordering::Relaxed);
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            done as u64,
            total.max(1) as u64,
            &format!("Series {series}, pyramid level {level}"),
        );
    }

    fn message(&self, message: &str) {
        let current = self
            .store
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&self.id).map(|job| job.summary.progress.clone()));
        if let Some(progress) = current {
            let _ = self.store.update_progress(
                &self.id,
                &progress.phase,
                progress.completed,
                progress.total,
                message,
            );
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}
