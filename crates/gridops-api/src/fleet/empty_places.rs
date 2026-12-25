//! The warning that a pool's jobs wait while places on its machines stand empty (#461), for
//! fleet health and the pool's page.

use std::collections::HashMap;

use gridops_core::autoscaling::{WaitingGitlabJob, waiting_gitlab_jobs};
use gridops_core::fleet::empty_places::{Cause, EmptyPlaces, empty_places};
use gridops_core::fleet_health::{Concern, ConcernSubject, Severity};
use serde::Serialize;
use sqlx::SqlitePool;

use super::health_live::span_text;
use crate::resources::PoolWaits;

/// A pool's waiting jobs, and its machines with places that stand empty meanwhile.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WaitingBesideEmptyPlaces {
    waiting_jobs: i64,
    machines: Vec<EmptyPlaces>,
}

/// The jobs each autoscaling pool has to start a runner for, GitHub's and GitLab's.
pub(super) fn with_gitlab(github: &PoolWaits, gitlab: &[WaitingGitlabJob]) -> PoolWaits {
    let mut waits = github.clone();
    for job in gitlab {
        if let Some(owner) = job.owner.as_ref().filter(|owner| !owner.manual) {
            waits
                .entry(owner.pool_id.clone())
                .or_default()
                .push(job.queued_at);
        }
    }
    waits
}

/// What the pool's page shows.
///
/// # Errors
/// A read failed: whether places stand empty is then unknown.
pub(super) async fn of_pool(
    db: &SqlitePool,
    pool_id: &str,
    now: i64,
) -> anyhow::Result<WaitingBesideEmptyPlaces> {
    let queue = crate::resources::fleet_queue_breakdown(db, now).await?;
    let waits = with_gitlab(&queue.queue.runnable, &waiting_gitlab_jobs(db).await?);
    Ok(match waits.get(pool_id) {
        Some(wait) => WaitingBesideEmptyPlaces {
            waiting_jobs: i64::try_from(wait.len())?,
            machines: empty_places(db, pool_id, wait, now).await?,
        },
        None => WaitingBesideEmptyPlaces {
            waiting_jobs: 0,
            machines: Vec::new(),
        },
    })
}

/// The `empty-places:<pool>` concerns.
pub(super) async fn concerns(
    db: &SqlitePool,
    waits: &PoolWaits,
    names: &HashMap<String, String>,
    now: i64,
) -> anyhow::Result<Vec<Concern>> {
    let mut concerns = Vec::new();
    for (pool_id, wait) in waits {
        let machines = empty_places(db, pool_id, wait, now).await?;
        let Some(since) = machines.iter().map(|machine| machine.since).min() else {
            continue;
        };
        let places: i64 = machines.iter().map(|machine| machine.places).sum();
        let name = names.get(pool_id).unwrap_or(pool_id);
        // Someone took these machines out or paused the starts, so that is for information only.
        let severity = if machines
            .iter()
            .all(|machine| matches!(machine.cause, Cause::NotActive | Cause::ProvisioningPaused))
        {
            Severity::Info
        } else {
            Severity::Warning
        };
        concerns.push(Concern {
            key: format!("empty-places:{pool_id}"),
            severity,
            title: format!(
                "{name}: {} while {}",
                counted(places, "place is empty", "places are empty"),
                counted(i64::try_from(wait.len())?, "job waits", "jobs wait"),
            ),
            detail: format!(
                "{}.",
                machines
                    .iter()
                    .map(|machine| format!(
                        "{} has had {} for {}: {}",
                        machine.name,
                        counted(machine.places, "empty place", "empty places"),
                        span_text(now - machine.since),
                        why(machine.cause),
                    ))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            subject: ConcernSubject::Pool(pool_id.clone()),
            link: Some(format!("/runner-pools/{pool_id}")),
            since: Some(since),
        });
    }
    concerns.sort_by(|left, right| left.key.cmp(&right.key));
    Ok(concerns)
}

fn counted(count: i64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn why(cause: Cause) -> &'static str {
    match cause {
        Cause::LimitTooLow => "the pool's maximum is too low",
        Cause::SlowRefill => "refilling takes too long",
        Cause::ProvisioningPaused => "new runners are paused in Settings",
        Cause::NotActive => "the machine is paused, draining or in maintenance",
        Cause::NoHeartbeat => "the machine sends no heartbeat",
        Cause::UnconfirmedRunner => "a runner on the machine couldn't be confirmed",
        Cause::FailedStarts => "too many runner starts failed on the machine",
        Cause::NotReady => "the machine or its runtime isn't ready",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridops_core::autoscaling::WaitingGitlabOwner;

    #[test]
    fn gitlab_jobs_wait_beside_github_ones_unless_only_a_manual_pool_runs_them() {
        let job = |queued_at, owner: Option<(&str, bool)>| WaitingGitlabJob {
            base_url: "https://gitlab.test".into(),
            job_id: queued_at,
            queued_at,
            category: None,
            job_name: None,
            project_path: None,
            owner: owner.map(|(pool_id, manual)| WaitingGitlabOwner {
                pool_id: pool_id.into(),
                manual,
            }),
        };
        let github = PoolWaits::from([("a".to_owned(), vec![7])]);
        let gitlab = [
            job(3, Some(("a", false))),
            job(4, Some(("b", false))),
            job(5, Some(("c", true))),
            job(6, None),
        ];
        assert_eq!(
            with_gitlab(&github, &gitlab),
            PoolWaits::from([("a".to_owned(), vec![7, 3]), ("b".to_owned(), vec![4])])
        );
    }
}
