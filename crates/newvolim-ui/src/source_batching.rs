//! Pure source-plane batch planning against the same admission contract as the server.
//!
//! A plane response may be small while decoding still needs complete storage blocks. Charge
//! each logical block at the widest supported scalar (four bytes), plus response framing.
//! This conservative bound also works for cropped planes and u8/u16 sources without querying
//! display state or duplicating the server's decoder/address planner.

use newvolim_protocol::{
    MAX_SOURCE_CHUNKS_PER_REQUEST, MAX_SOURCE_CHUNK_BYTES_PER_REQUEST,
    SOURCE_CHUNK_BUDGET_HEADER_BYTES, SOURCE_CHUNK_BUDGET_RECORD_BYTES,
};
use std::ops::Range;

pub(crate) fn source_batch_ranges(
    extents: impl IntoIterator<Item = [u32; 3]>,
) -> Result<Vec<Range<usize>>, String> {
    source_batch_ranges_with_limit(extents, MAX_SOURCE_CHUNKS_PER_REQUEST)
}

/// Batches for the content-addressed `GET`, which names at most
/// [`newvolim_protocol::MAX_CONTENT_CHUNKS_PER_GET`] entries under the same byte budget.
pub(crate) fn content_batch_ranges(
    extents: impl IntoIterator<Item = [u32; 3]>,
) -> Result<Vec<Range<usize>>, String> {
    source_batch_ranges_with_limit(extents, newvolim_protocol::MAX_CONTENT_CHUNKS_PER_GET)
}

fn source_batch_ranges_with_limit(
    extents: impl IntoIterator<Item = [u32; 3]>,
    max_count: usize,
) -> Result<Vec<Range<usize>>, String> {
    let max_count = max_count.clamp(1, MAX_SOURCE_CHUNKS_PER_REQUEST);
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut bytes = SOURCE_CHUNK_BUDGET_HEADER_BYTES;
    for extent in extents {
        if extent.contains(&0) {
            return Err("source chunk extent must be nonzero".into());
        }
        let charge = extent
            .into_iter()
            .try_fold(4_usize, |bytes, size| bytes.checked_mul(size as usize))
            .and_then(|bytes| bytes.checked_add(SOURCE_CHUNK_BUDGET_RECORD_BYTES))
            .ok_or("source chunk byte size overflow")?;
        if charge > MAX_SOURCE_CHUNK_BYTES_PER_REQUEST - SOURCE_CHUNK_BUDGET_HEADER_BYTES {
            return Err("one source chunk exceeds the per-request byte budget".into());
        }
        if end - start == max_count || bytes > MAX_SOURCE_CHUNK_BYTES_PER_REQUEST - charge {
            ranges.push(start..end);
            start = end;
            bytes = SOURCE_CHUNK_BUDGET_HEADER_BYTES;
        }
        bytes += charge;
        end += 1;
    }
    if start != end {
        ranges.push(start..end);
    }
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_payload_limit_still_leaves_room_for_framing() {
        // The reported 67,109,136-byte charge: 32 * 2 MiB + 16 + 32 * 8.
        let extents = vec![[128, 128, 32]; 32];
        let ranges = source_batch_ranges(extents.iter().copied()).unwrap();
        assert_eq!(ranges, vec![0..31, 31..32]);
        for range in ranges {
            let charged = SOURCE_CHUNK_BUDGET_HEADER_BYTES
                + extents[range]
                    .iter()
                    .map(|e| {
                        e.iter().map(|x| *x as usize).product::<usize>() * 4
                            + SOURCE_CHUNK_BUDGET_RECORD_BYTES
                    })
                    .sum::<usize>();
            assert!(charged <= MAX_SOURCE_CHUNK_BYTES_PER_REQUEST);
        }
    }

    #[test]
    fn variable_edge_chunks_and_count_limit_preserve_order_and_coverage() {
        assert_eq!(source_batch_ranges([]).unwrap(), Vec::<Range<usize>>::new());
        assert_eq!(
            source_batch_ranges([[128, 128, 32]; 31].into_iter().chain([[8, 8, 1]])).unwrap(),
            vec![0..32]
        );
        assert_eq!(
            source_batch_ranges([[1, 1, 1]; 257]).unwrap(),
            vec![0..256, 256..257]
        );
        assert!(source_batch_ranges([[u32::MAX; 3]]).is_err());
        assert!(source_batch_ranges([[0, 1, 1]]).is_err());
        assert!(source_batch_ranges([[256, 256, 256]]).is_err());
    }

    #[test]
    fn content_batches_name_at_most_the_get_limit_under_the_same_byte_budget() {
        let limit = newvolim_protocol::MAX_CONTENT_CHUNKS_PER_GET;
        assert_eq!(
            content_batch_ranges(vec![[1, 1, 1]; 2 * limit + 1]).unwrap(),
            vec![0..limit, limit..2 * limit, 2 * limit..2 * limit + 1]
        );
        // The byte budget still splits earlier than the count limit.
        assert_eq!(
            content_batch_ranges(vec![[128, 128, 32]; 32]).unwrap(),
            vec![0..31, 31..32]
        );
        assert!(content_batch_ranges([[0, 1, 1]]).is_err());
    }
}
