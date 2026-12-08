use std::hash::Hash;

use rapidhash::RapidHashMap;

const RRF_K: f64 = 60.0;
const MIN_CANDIDATES: usize = 20;

pub(crate) struct Fused<T> {
    pub(crate) row: T,
    pub(crate) score: f64,
    pub(crate) bm25_rank: Option<usize>,
    pub(crate) dense_rank: Option<usize>,
}

/// How many rows to ask each index for so fusion has more to rank than the
/// `limit` it returns.
pub(crate) fn candidate_pool(limit: usize) -> usize {
    limit.saturating_mul(3).max(MIN_CANDIDATES)
}

/// Reciprocal rank fusion of a BM25 and a dense ranking, highest score first,
/// ties by key.
pub(crate) fn fuse<T, K, F>(bm25: Vec<T>, dense: Vec<T>, key: F) -> Vec<Fused<T>>
where
    K: Hash + Eq + Ord,
    F: Fn(&T) -> K,
{
    let mut fused: RapidHashMap<K, Fused<T>> = RapidHashMap::default();
    for (is_bm25, rows) in [(true, bm25), (false, dense)] {
        for (index, row) in rows.into_iter().enumerate() {
            let rank = index + 1;
            let hit = fused.entry(key(&row)).or_insert_with(|| Fused {
                row,
                score: 0.0,
                bm25_rank: None,
                dense_rank: None,
            });
            hit.score += 1.0 / (RRF_K + rank as f64);
            if is_bm25 {
                hit.bm25_rank = Some(rank);
            } else {
                hit.dense_rank = Some(rank);
            }
        }
    }
    let mut hits: Vec<(K, Fused<T>)> = fused.into_iter().collect();
    hits.sort_by(|(left_key, left), (right_key, right)| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left_key.cmp(right_key))
    });
    hits.into_iter().map(|(_, hit)| hit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_in_both_rankings_outranks_a_row_in_one() {
        let hits = fuse(vec!["a", "b"], vec!["b", "c"], |row| *row);
        let order: Vec<&str> = hits.iter().map(|hit| hit.row).collect();
        assert_eq!(order, ["b", "a", "c"]);
        assert_eq!((hits[0].bm25_rank, hits[0].dense_rank), (Some(2), Some(1)));
        assert_eq!((hits[1].bm25_rank, hits[1].dense_rank), (Some(1), None));
    }

    #[test]
    fn the_candidate_pool_is_wider_than_the_limit() {
        assert_eq!(candidate_pool(1), MIN_CANDIDATES);
        assert_eq!(candidate_pool(8), 24);
        assert_eq!(candidate_pool(50), 150);
    }
}
