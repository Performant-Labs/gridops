//! A pool's demand, read once per pass (#405).
//!
//! `pool_demand` walks every waiting job of a pool: with 140,000 jobs, 150 of
//! them waiting, one call takes some 80 ms in a debug build. The eviction of an
//! idle fleet runner has to know whether a job waits behind another pool's start
//! request, so it asks for that pool's demand; the pool's own pass asks for it
//! too, and reads its own fresh ([`PassDemands::fresh`]): what it plans from is
//! never older than its own pass. Another pool's eviction takes whatever was
//! read in this pass, which is all that it needs to know whether a job waits.
//!
//! A pass that evicts nothing asks for no other pool's demand, so it costs
//! nothing more than before.

use std::collections::HashMap;

use anyhow::Result;
use gridops_core::{PoolDemand, pool_demand};
use sqlx::SqlitePool;
use tokio::sync::Mutex;

/// The demands read in the pass that is running, by pool.
#[derive(Debug, Default)]
pub(super) struct PassDemands {
    read: Mutex<HashMap<String, PoolDemand>>,
    /// How many times each pool's was read from the database, ever.
    #[cfg(test)]
    reads: std::sync::Mutex<HashMap<String, u64>>,
}

impl PassDemands {
    /// A new pass begins: what was read before is out of date.
    pub(super) async fn begin_pass(&self) {
        self.read.lock().await.clear();
    }

    /// The demand of pool `pool_id` in this pass, read now if nothing has asked
    /// for it yet. Of two passes at once the second waits for the first's read.
    pub(super) async fn of(
        &self,
        database: &SqlitePool,
        pool_id: &str,
        queue_scale_factor: i64,
    ) -> Result<PoolDemand> {
        let mut read = self.read.lock().await;
        if let Some(demand) = read.get(pool_id) {
            return Ok(demand.clone());
        }
        let demand = pool_demand(database, pool_id, queue_scale_factor).await?;
        #[cfg(test)]
        self.count_read(pool_id);
        read.insert(pool_id.to_owned(), demand.clone());
        Ok(demand)
    }

    #[cfg(test)]
    fn count_read(&self, pool_id: &str) {
        *self
            .reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(pool_id.to_owned())
            .or_default() += 1;
    }

    /// The demand of pool `pool_id` read now, for the pool's own pass: it plans
    /// starts and removals from it, so it must not be older than the pass of
    /// that pool. It replaces what another pool's eviction read earlier.
    pub(super) async fn fresh(
        &self,
        database: &SqlitePool,
        pool_id: &str,
        queue_scale_factor: i64,
    ) -> Result<PoolDemand> {
        let demand = pool_demand(database, pool_id, queue_scale_factor).await?;
        #[cfg(test)]
        self.count_read(pool_id);
        self.read
            .lock()
            .await
            .insert(pool_id.to_owned(), demand.clone());
        Ok(demand)
    }

    /// How many times the demand of `pool_id` was read from the database, for
    /// the tests.
    #[cfg(test)]
    pub(super) fn reads_of(&self, pool_id: &str) -> u64 {
        self.reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(pool_id)
            .copied()
            .unwrap_or_default()
    }
}
