//! The window's job timing by pool (#505), pure: folds the window's
//! [`HourlyJobRow`]s (rolled or live, the rows health's usage folds) into
//! each pool's job count, queue-wait histogram and run-time histogram,
//! summed over machines and categories. It names pools only, and leaves out
//! the jobs on runners `GridOps` does not manage. No I/O here.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{
    HISTOGRAM_BUCKETS, HISTOGRAM_LOWER_BOUNDS_MILLIS, HealthWindow, Histogram, HourlyJobRow,
    UNMANAGED, hour::ceil_hour,
};

/// One pool's jobs in the window. `jobs` is the sum of each histogram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolTiming {
    pub pool_id: String,
    /// Final-attempt jobs completed in the window.
    pub jobs: u64,
    pub wait_histogram: Histogram,
    pub duration_histogram: Histogram,
}

/// `GET /api/v1/fleet/job-timing`'s response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobTiming {
    pub window: HealthWindow,
    pub generated_at: i64,
    /// The first whole hour of the window, as health reads it.
    pub from: i64,
    pub to: i64,
    /// The lower bound of each histogram bucket.
    pub bucket_lower_bounds_ms: [i64; HISTOGRAM_BUCKETS],
    /// The pools with jobs in the window, in id order.
    pub pools: Vec<PoolTiming>,
}

/// The job timing of `window` at `now`, from the window's `rows`.
#[must_use]
pub fn job_timing(window: HealthWindow, now: i64, rows: &[HourlyJobRow]) -> JobTiming {
    let mut pools: BTreeMap<&str, PoolTiming> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| row.pool_id != UNMANAGED && row.job_count > 0)
    {
        let pool = pools.entry(&row.pool_id).or_insert_with(|| PoolTiming {
            pool_id: row.pool_id.clone(),
            jobs: 0,
            wait_histogram: [0; HISTOGRAM_BUCKETS],
            duration_histogram: [0; HISTOGRAM_BUCKETS],
        });
        pool.jobs += row.job_count;
        for bucket in 0..HISTOGRAM_BUCKETS {
            pool.wait_histogram[bucket] += row.wait_histogram[bucket];
            pool.duration_histogram[bucket] += row.duration_histogram[bucket];
        }
    }
    JobTiming {
        window,
        generated_at: now,
        from: ceil_hour(now - window.millis()),
        to: now,
        bucket_lower_bounds_ms: HISTOGRAM_LOWER_BOUNDS_MILLIS,
        pools: pools.into_values().collect(),
    }
}
