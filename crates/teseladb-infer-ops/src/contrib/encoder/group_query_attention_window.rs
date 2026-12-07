// Origin: 70b49effee114f38cc6d8e1bd8c6b4ffbce3c7f0cb010e78f25304a47d0313b4
//! The windowed key-value cache of GroupQueryAttention (026 T262), from the original's `group_query_attention.cc`
//! (`sliding_window_cache=1`). The cache keeps the most recent positions of the sequence at indices `[0, L)` with
//! `W <= L <= C`, `W` the attention window and `C` the capacity of the buffer. The causal and local-window masks
//! depend only on the distance between a query and a key, so the attention runs unchanged against lengths relative to
//! the cache; the rotary positions, the only absolute ones, are applied before. New entries are appended at `end`;
//! when an append would pass `C` the cache drops `gap = C - W + 1` rows at once, so it compacts once every `gap`
//! steps. `end` is a function of the absolute past length alone, so the operator keeps no state between runs. A step
//! whose compaction would drop rows its own earliest query still reads runs against a staging cache of `end + S`
//! entries, and only the tail that survives is written back.

/// The rows of one batch in one windowed step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowedStep {
    /// The first resident row read out of the real cache (the shift of a compaction in place).
    pub(super) seed_offset: usize,
    /// The resident rows carried into the buffer the attention runs against.
    pub(super) seed_rows: usize,
    /// The first row of the staging buffer written back into the real cache.
    pub(super) write_offset: usize,
    /// The rows written back (0 when the step ran in place).
    pub(super) write_rows: usize,
}

/// The plan of one windowed step.
#[derive(Clone, Debug, Default)]
pub(super) struct WindowedPlan {
    pub(super) steps: Vec<WindowedStep>,
    /// `seqlens_k` relative to the cache.
    pub(super) cache_seqlens_k: Vec<i32>,
    pub(super) use_staging: bool,
    /// The capacity of the buffer the attention runs against.
    pub(super) staged_capacity: usize,
}

/// The original's `WindowedCacheEnd`: one past the last resident row, where the next entry goes. Whole blocks of
/// `gap` rows are reclaimed at once, which keeps `end` in `[C - gap + 1, C]` once the cache has filled. The
/// arithmetic is in 64 bits, as the original's, for a `seqlens_k` near the largest 32-bit value.
pub(super) fn windowed_cache_end(past_sequence_length: i64, capacity: i64, gap: i64) -> i64 {
    if past_sequence_length <= capacity {
        return past_sequence_length; // still filling: nothing has been reclaimed yet
    }
    let overflow = past_sequence_length - capacity;
    let reclaimed = gap * ((overflow + gap - 1) / gap);
    past_sequence_length - reclaimed
}

/// The original's `PlanWindowedKvCache`: the rows of each batch, the cache-relative `seqlens_k`, and whether the step
/// needs a staging cache. `seqlens_k[b]` is the absolute total length less one, `P + S - 1`.
pub(super) fn plan_windowed_kv_cache(
    seqlens_k: &[i32],
    sequence_length: usize,
    capacity: usize,
    local_window_size: usize,
) -> WindowedPlan {
    let (s, c, w) = (sequence_length as i64, capacity as i64, local_window_size as i64);
    // The checks of the inputs make the capacity at least the window, so the gap is at least 1.
    let gap = c - w + 1;
    let mut steps = vec![WindowedStep::default(); seqlens_k.len()];
    let mut max_resident = 0i64;
    let mut use_staging = false;
    for (step, &k) in steps.iter_mut().zip(seqlens_k) {
        // A seqlens_k that is too small gives no past rather than a negative one.
        let past_sequence_length = (i64::from(k) + 1 - s).max(0);
        let end_before = windowed_cache_end(past_sequence_length, c, gap);
        let end_after = windowed_cache_end(past_sequence_length + s, c, gap);
        let kept = end_after - s; // resident rows that survive this step
        // The first new row is read by a query that reaches W - 1 rows back, so compacting in place to `kept` rows is
        // valid only while that much history survives.
        let required = past_sequence_length.min(w - 1);
        use_staging = use_staging || kept < required;
        step.seed_rows = end_before as usize;
        step.seed_offset = (end_before - kept) as usize; // rows dropped off the front, 0 on a drifting step
        max_resident = max_resident.max(end_before);
    }
    let staged_capacity = if use_staging { (max_resident + s) as usize } else { capacity };
    let cache_seqlens_k = steps
        .iter_mut()
        .map(|step| {
            if use_staging {
                // Seed the staging cache with everything resident, then write back the tail the layout keeps.
                step.write_offset = step.seed_offset;
                step.write_rows = step.seed_rows + sequence_length - step.seed_offset;
                step.seed_offset = 0;
            } else {
                step.seed_rows -= step.seed_offset; // becomes `kept`; no shift on a drifting step
            }
            (step.seed_rows + sequence_length) as i32 - 1
        })
        .collect();
    WindowedPlan { steps, cache_seqlens_k, use_staging, staged_capacity }
}

/// The capacities of the two caches [`move_kv_cache_rows`] moves rows between.
#[derive(Clone, Copy, Debug)]
pub(super) struct RowMove {
    pub(super) kv_num_heads: usize,
    pub(super) src_capacity: usize,
    pub(super) dst_capacity: usize,
    /// The elements of a row.
    pub(super) row: usize,
    /// Whether the rows are the tail written back (`write_offset`, `write_rows`) or the seed (`seed_offset`,
    /// `seed_rows`).
    pub(super) write_back: bool,
}

/// The original's `MoveKvCacheRows`: whole rows of each (batch, key-value head) from `src` to `dst`, two
/// `(B, N_kv, capacity, row)` caches whose capacities may differ. `src` and `dst` are the same buffer for the shift in
/// place of a compaction; the rows move to the front, so a forward copy is right.
pub(super) fn move_kv_cache_rows<T: Copy>(
    src: Option<&[T]>,
    dst: &mut [T],
    steps: &[WindowedStep],
    m: &RowMove,
) {
    for (unit, step) in (0..steps.len() * m.kv_num_heads).map(|u| (u, &steps[u / m.kv_num_heads])) {
        let (offset, rows) = if m.write_back {
            (step.write_offset, step.write_rows)
        } else {
            (step.seed_offset, step.seed_rows)
        };
        if rows == 0 {
            continue;
        }
        let from = (unit * m.src_capacity + offset) * m.row;
        let to = unit * m.dst_capacity * m.row;
        let len = rows * m.row;
        match src {
            Some(src) => dst[to..to + len].copy_from_slice(&src[from..from + len]),
            None if from != to => dst.copy_within(from..from + len, to),
            None => {}
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_end_stays_in_the_last_gap_once_the_cache_has_filled() {
        assert_eq!(windowed_cache_end(5, 8, 3), 5);
        assert_eq!(windowed_cache_end(9, 8, 3), 6);
        assert_eq!(windowed_cache_end(11, 8, 3), 8);
        assert_eq!(windowed_cache_end(12, 8, 3), 6);
        // 2147483647 - 8 leaves 2 over a multiple of 3: one more row than the overflow is reclaimed.
        assert_eq!(windowed_cache_end(i64::from(i32::MAX), 8, 3), 7);
    }

    #[test]
    fn a_drifting_decode_step_runs_in_place() {
        // Capacity 8, window 6 (gap 3): past 6 + 1 new = 7 rows, nothing reclaimed.
        let plan = plan_windowed_kv_cache(&[6], 1, 8, 6);
        assert!(!plan.use_staging);
        assert_eq!(
            plan.steps[0],
            WindowedStep { seed_offset: 0, seed_rows: 6, write_offset: 0, write_rows: 0 }
        );
        assert_eq!(plan.cache_seqlens_k, vec![6]);
        assert_eq!(plan.staged_capacity, 8);
    }

    #[test]
    fn a_compacting_step_drops_a_gap_from_the_front() {
        // Past 8 fills the cache; one more row reclaims 3: the 5 newest rows stay, the new one goes after them.
        let plan = plan_windowed_kv_cache(&[8], 1, 8, 6);
        assert!(!plan.use_staging);
        assert_eq!(plan.steps[0].seed_offset, 3);
        assert_eq!(plan.steps[0].seed_rows, 5);
        assert_eq!(plan.cache_seqlens_k, vec![5]);
        let mut cache: Vec<u8> = (0..8).collect();
        let m = RowMove {
            kv_num_heads: 1,
            src_capacity: 8,
            dst_capacity: 8,
            row: 1,
            write_back: false,
        };
        move_kv_cache_rows(None, &mut cache, &plan.steps, &m);
        assert_eq!(&cache[..5], &[3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_long_step_runs_against_a_staging_cache() {
        // Capacity 4, window 4 (gap 1): past 4 and 3 new rows would drop rows the first new query reads.
        let plan = plan_windowed_kv_cache(&[6], 3, 4, 4);
        assert!(plan.use_staging);
        assert_eq!(plan.staged_capacity, 4 + 3);
        assert_eq!(
            plan.steps[0],
            WindowedStep { seed_offset: 0, seed_rows: 4, write_offset: 3, write_rows: 4 }
        );
        assert_eq!(plan.cache_seqlens_k, vec![6]);
    }
}
