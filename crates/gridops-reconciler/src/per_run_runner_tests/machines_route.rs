//! The start order in a pool that runs on fleet machines only (#409): an older
//! waiting job, plain or for its run's own runner, is served before a younger one
//! that could start in its place, until all of them are served.
//!
//! Whole reconciler passes on the real database file. After each the machines
//! answer the commands they were given, and GitHub hands each idle runner the job
//! that has waited longest of those the runner's registration can take. So what
//! is checked is which job got a runner, and when.

use gridops_core::fleet::PlacementId;

use super::blocked_starts::number;
use super::queued_jobs::{Full, full, left, plain_job};
use super::silent_machines::another_run;
use super::*;

/// The labels of a plain job that only an arm64 runner takes, joined as in JSON.
const ON_ARM64: &str = "self-hosted-linux-fast\",\"arm64";

/// More passes than any job here needs to get its runner once it has its turn.
const PASSES: usize = 8;

/// `pool-gh` with its warm runners, all on the first machine (x64), and what has
/// happened since.
struct Queue {
    fleet: Fleet,
    warm: Vec<String>,
    /// How many runners were registered for the setup.
    before: usize,
    /// The jobs GitHub has handed out, in order.
    served: Vec<i64>,
    /// What each pass left behind, for a failure's message.
    trace: Vec<String>,
}

impl Queue {
    /// A pool or a machine that `count` warm runners fill, each seen listening for
    /// long enough to make way.
    async fn full(what: Full, count: usize) -> Result<Self> {
        let (fleet, warm) = full(what, count).await?;
        let before = fleet.setup.github_registrations.accepted().len();
        assert_eq!(before, count, "the setup: the warm runners");
        Ok(Self {
            fleet,
            warm,
            before,
            served: Vec::new(),
            trace: Vec::new(),
        })
    }

    fn database(&self) -> &SqlitePool {
        &self.fleet.setup.app.database
    }

    /// A second machine, with room for eight runners of a platform of its own:
    /// Linux on arm64. It answers its commands, as the first one does.
    async fn add_arm64_machine(&mut self) -> Result<()> {
        let host = self.fleet.add_machine(1, 8000).await?;
        sql(
            self.database(),
            &format!(
                "UPDATE fleet_hosts SET architecture='arm64' WHERE id='{host}';
                 UPDATE host_backends SET architecture='arm64',
                   capabilities_json=json_set(capabilities_json,'$.architecture','arm64') WHERE host_id='{host}';
                 INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                     requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
                   SELECT 'c1000000-0000-4000-8000-000000000410',pool_id,'arm64',1,1,runtime_kind,execution_os,'arm64',mode,
                     requires_docker_socket,1,image,'[]',1000,1024,0,placement,2,2 FROM pool_execution_profiles WHERE pool_id='pool-gh';
                 INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
                   SELECT 'c1000000-0000-4000-8000-000000000410',target_id,1 FROM profile_ci_targets LIMIT 1;"
            ),
        )
        .await
    }

    /// The pool serves repositories 10 and 11, each with runners of its own, and
    /// the warm ones are repository 10's.
    async fn of_two_repositories(&self) -> Result<()> {
        of_two_repositories(self.database()).await?;
        sql(
            self.database(),
            "UPDATE runners SET target_repository_id=10 WHERE pool_id='pool-gh'",
        )
        .await
    }

    /// A pass; then the machines do what they were asked. They prove a runner gone
    /// only if `prove`. GitHub hands out the jobs its idle runners can take, and a
    /// minute passes on the reconciler's clock.
    async fn turn(&mut self, prove: bool) -> Result<()> {
        self.fleet.pass().await?;
        let asked: Vec<(String, String)> = sqlx::query_as(
            "SELECT placement_id,kind FROM host_commands
              WHERE state='pending' AND kind IN ('prepare_environment','start_runner','cleanup') ORDER BY cursor",
        )
        .fetch_all(self.database())
        .await?;
        for (placement, kind) in asked {
            let placement: PlacementId = placement.parse()?;
            match kind.as_str() {
                "prepare_environment" => self.fleet.prepared(placement).await?,
                "start_runner" => self.fleet.started(placement).await?,
                _ if prove => self.fleet.cleaned(placement).await?,
                _ => {}
            }
        }
        self.hand_out().await?;
        self.note().await?;
        the_clock_moves(1).await;
        Ok(())
    }

    /// GitHub gives every idle runner the oldest queued job that asks for nothing
    /// but labels the runner was registered with, where it was registered.
    async fn hand_out(&mut self) -> Result<()> {
        for registration in self.fleet.setup.github_registrations.accepted() {
            let database = &self.fleet.setup.app.database;
            let labels = serde_json::to_string(&sorted(&registration.labels))?;
            let job: Option<i64> = sqlx::query_scalar(
                "SELECT job.id FROM runners r JOIN workflow_jobs job ON job.status='queued'
                   JOIN workflow_runs run ON run.id=job.run_id
                  WHERE r.name=? AND r.status='online' AND r.busy=0 AND r.deleted_at IS NULL
                    AND COALESCE(r.target_repository_id,run.repository_id)=run.repository_id
                    AND NOT EXISTS (SELECT 1 FROM json_each(job.labels) asked
                                     WHERE lower(asked.value) NOT IN (SELECT value FROM json_each(?)))
                  ORDER BY job.created_at,job.id LIMIT 1",
            )
            .bind(&registration.name)
            .bind(labels)
            .fetch_optional(database)
            .await?;
            if let Some(job) = job {
                let (now, name) = (now_millis(), &registration.name);
                sql(
                    database,
                    &format!(
                        "UPDATE workflow_jobs SET status='in_progress',runner_name='{name}',started_at={now},updated_at={now} WHERE id={job};
                         UPDATE runners SET status='busy',busy=1,current_job_id={job},updated_at={now} WHERE name='{name}';"
                    ),
                )
                .await?;
                self.served.push(job);
            }
        }
        Ok(())
    }

    /// Notes what the pass left, for a failure's message.
    async fn note(&mut self) -> Result<()> {
        let database = &self.fleet.setup.app.database;
        let unproven = number(
            database,
            "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
              WHERE r.deleted_at IS NOT NULL AND p.local_absence_proven_at IS NULL",
        )
        .await?;
        let requests: Vec<Option<i64>> = sqlx::query_scalar(
            "SELECT r.target_run_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
              WHERE i.status='queued' ORDER BY i.created_at,i.rowid",
        )
        .fetch_all(database)
        .await?;
        let warm = left(database, &self.warm).await?;
        self.trace.push(format!(
            "pass {}: warm {warm:?}, gone but not proved {unproven}, requests waiting {requests:?}, served {:?}",
            self.trace.len() + 1,
            self.served
        ));
        Ok(())
    }

    fn trace(&self) -> String {
        format!("\n{}", self.trace.join("\n"))
    }

    async fn warm_gone(&self) -> Result<usize> {
        Ok(self.warm.len() - left(self.database(), &self.warm).await?.len())
    }

    /// Job `job` is over, and its runner exits, as one for a single job does.
    async fn ends(&self, job: i64) -> Result<()> {
        let now = now_millis();
        sql(
            self.database(),
            &format!(
                "UPDATE workflow_jobs SET status='completed',conclusion='success',completed_at={now},updated_at={now} WHERE id={job};
                 UPDATE runners SET status='failed',busy=0,current_job_id=NULL,updated_at={now} WHERE current_job_id={job};"
            ),
        )
        .await
    }

    /// Passes until `count` jobs have been handed out, each over before the next
    /// place comes free. Answers the jobs in the order they got their runners.
    async fn one_after_another(&mut self, count: usize) -> Result<Vec<i64>> {
        for _ in 0..count {
            let before = self.served.len();
            for _ in 0..PASSES {
                self.turn(true).await?;
                if self.served.len() > before {
                    break;
                }
            }
            for &job in &self.served[before..] {
                self.ends(job).await?;
            }
        }
        Ok(self.served.clone())
    }

    /// What the runners registered since the setup are for, in order.
    fn registered(&self) -> Vec<Option<i64>> {
        registered(&self.fleet.setup).split_off(self.before)
    }

    /// What the runners the machines took since the setup are for, in order.
    async fn placed(&self) -> Result<Vec<Option<i64>>> {
        Ok(sqlx::query_scalar(
            "SELECT r.target_run_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
              WHERE r.id NOT IN (SELECT value FROM json_each(?)) ORDER BY p.created_at,p.rowid",
        )
        .bind(serde_json::to_string(&self.warm)?)
        .fetch_all(self.database())
        .await?)
    }

    /// Every job of `expected` gets its runner in that order, one after another:
    /// by what GitHub handed out, by the registrations and by the machines'
    /// placements. Otherwise says what happened.
    async fn wrong_order(&mut self, expected: &[i64]) -> Result<Option<String>> {
        let served = self.one_after_another(expected.len()).await?;
        let purposes = expected.iter().copied().map(purpose).collect::<Vec<_>>();
        let (registered, placed) = (self.registered(), self.placed().await?);
        let in_order = served == expected
            && registered.starts_with(&purposes)
            && placed.starts_with(&purposes);
        Ok((!in_order).then(|| {
            format!(
                "jobs served {served:?}, not {expected:?}; registered for {registered:?}, placed for {placed:?}:{}",
                self.trace()
            )
        }))
    }
}

/// `pool-gh` serves repositories 10 and 11, each with runners of its own, and every
/// machine there is may serve both.
pub(super) async fn of_two_repositories(database: &SqlitePool) -> Result<()> {
    use gridops_core::fleet::{CiTarget, ExternalId, targets};
    sql(
        database,
        "UPDATE runner_pools SET scope='repository',repository_id=10 WHERE id='pool-gh';
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('pool-gh',10,1),('pool-gh',11,2);",
    )
    .await?;
    for repository in [10, 11] {
        let target = targets::ensure_target(
            database,
            &CiTarget::GithubRepository {
                installation_id: ExternalId::new(1)?,
                repository_id: ExternalId::new(repository)?,
            },
        )
        .await?;
        targets::link_pool_target(database, "pool-gh", &target).await?;
        sql(
            database,
            &format!(
                "INSERT OR IGNORE INTO host_target_grants (host_id,target_id,allow_schedule,allow_docker_socket,revision)
                   SELECT id,'{target}',1,1,1 FROM fleet_hosts;
                 INSERT OR IGNORE INTO profile_ci_targets (profile_id,target_id,enabled)
                   SELECT id,'{target}',1 FROM pool_execution_profiles WHERE pool_id='pool-gh';"
            ),
        )
        .await?;
    }
    Ok(())
}

/// What a runner for `job` is registered for: its run, whose number times ten the
/// job is, or `None` for the plain jobs, from 2000 on.
fn purpose(job: i64) -> Option<i64> {
    (job < 2000).then_some(job / 10)
}

/// Why the warm runner can't take the plain job of a case.
#[derive(Clone, Copy, Debug)]
enum Unfit {
    /// The job asks for `arm64`, which another machine has.
    Architecture,
    /// The job is another repository's, in a pool of repositories.
    Repository,
}

/// What `what` says is full of one warm runner. Run 100 has waited for `run`
/// minutes, and plain job 2000, which the warm runner can't take, for `plain`.
async fn a_run_and_a_plain_job(what: Full, unfit: Unfit, run: i64, plain: i64) -> Result<Queue> {
    let mut queue = Queue::full(what, 1).await?;
    match unfit {
        Unfit::Architecture => queue.add_arm64_machine().await?,
        Unfit::Repository => queue.of_two_repositories().await?,
    }
    seen_listening(&queue.fleet.setup).await?;
    let database = queue.database();
    match unfit {
        Unfit::Architecture => plain_job(database, 2000, plain, ON_ARM64).await?,
        Unfit::Repository => {
            plain_job(database, 2000, plain, LABEL).await?;
            sql(
                database,
                "UPDATE workflow_runs SET repository_id=11 WHERE id=200",
            )
            .await?;
        }
    }
    another_run(database, 100, run).await?;
    Ok(queue)
}

/// The pool is full with one warm runner, which can't take the older plain job.
/// The job gets the place, and the younger run the next one.
#[tokio::test]
async fn an_older_plain_job_gets_the_place_of_a_full_pools_warm_runner_before_a_run() -> Result<()>
{
    let mut wrong = Vec::new();
    for unfit in [Unfit::Architecture, Unfit::Repository] {
        let mut queue = a_run_and_a_plain_job(Full::Pool, unfit, 3, 8).await?;
        if let Some(order) = queue.wrong_order(&[2000, 1000]).await? {
            wrong.push(format!("{unfit:?}: {order}"));
        }
        queue.fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The other way round: the older run gets the place, and the younger plain job
/// the next one.
#[tokio::test]
async fn an_older_run_gets_the_place_of_a_full_pools_warm_runner_before_a_plain_job() -> Result<()>
{
    let mut wrong = Vec::new();
    for unfit in [Unfit::Architecture, Unfit::Repository] {
        let mut queue = a_run_and_a_plain_job(Full::Pool, unfit, 8, 3).await?;
        if let Some(order) = queue.wrong_order(&[1000, 2000]).await? {
            wrong.push(format!("{unfit:?}: {order}"));
        }
        queue.fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The pool has room and its only machine is full with the warm runner, so that a
/// start request waits there. The older job, plain or a run's, gets the machine's
/// room, and the younger one after it.
#[tokio::test]
async fn the_older_job_gets_the_room_of_a_full_machines_warm_runner() -> Result<()> {
    let mut wrong = Vec::new();
    for (run, plain, expected) in [(3, 8, [2000, 1000]), (8, 3, [1000, 2000])] {
        let mut queue = a_run_and_a_plain_job(Full::Machine, Unfit::Repository, run, plain).await?;
        if let Some(order) = queue.wrong_order(&expected).await? {
            wrong.push(format!(
                "the run waits {run} minutes, the plain job {plain}: {order}"
            ));
        }
        queue.fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A plain job waits between two runs, and places come free one after another, the
/// first by the warm runner and the others by the end of a job: in a full pool and
/// on a full machine, each goes to the job that has waited longest.
#[tokio::test]
async fn two_runs_and_a_plain_job_between_them_are_served_by_age() -> Result<()> {
    let mut wrong = Vec::new();
    for (what, unfit) in [
        (Full::Pool, Unfit::Architecture),
        (Full::Pool, Unfit::Repository),
        (Full::Machine, Unfit::Repository),
    ] {
        let mut queue = a_run_and_a_plain_job(what, unfit, 9, 6).await?;
        another_run(queue.database(), 101, 3).await?;
        if let Some(order) = queue.wrong_order(&[1000, 2000, 1010]).await? {
            wrong.push(format!("full {what:?}, {unfit:?}: {order}"));
        }
        queue.fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Three warm runners fill the pool and three jobs wait for its places, the second
/// a run's or a plain one that none of the warm runners can take. While a machine
/// has not proved a runner gone no other goes, pass after pass. Each proof brings
/// one job its runner, in the order of age, and costs one more warm runner while a
/// job still waits.
async fn each_place_costs_one(plain_in_between: bool) -> Result<()> {
    let mut queue = Queue::full(Full::Pool, 3).await?;
    queue.add_arm64_machine().await?;
    seen_listening(&queue.fleet.setup).await?;
    let expected = if plain_in_between {
        plain_job(queue.database(), 2000, 6, ON_ARM64).await?;
        [1000, 2000, 1010]
    } else {
        another_run(queue.database(), 102, 6).await?;
        [1000, 1020, 1010]
    };
    another_run(queue.database(), 100, 9).await?;
    another_run(queue.database(), 101, 3).await?;
    for place in 1..=expected.len() {
        for _ in 0..PASSES {
            queue.turn(false).await?;
            assert!(
                queue.warm_gone().await? <= place && queue.served == expected[..place - 1],
                "place {place} is not proved free, and a warm runner too many went or a job was served:{}",
                queue.trace()
            );
        }
        assert_eq!(
            queue.warm_gone().await?,
            place,
            "place {place}: warm runners gone:{}",
            queue.trace()
        );
        queue.turn(true).await?;
        for _ in 0..PASSES {
            if queue.served.len() >= place {
                break;
            }
            queue.turn(false).await?;
            // One for the next place may go before this job has its runner.
            assert!(
                queue.warm_gone().await? <= place + 1,
                "place {place} is free, and more than one other warm runner went:{}",
                queue.trace()
            );
        }
        assert_eq!(
            queue.served,
            expected[..place],
            "place {place}: jobs served:{}",
            queue.trace()
        );
    }
    let purposes = expected.map(purpose);
    assert_eq!(queue.registered(), purposes, "{}", queue.trace());
    assert_eq!(queue.placed().await?, purposes, "{}", queue.trace());
    queue.fleet.finish().await
}

/// Three runs wait.
#[tokio::test]
async fn each_place_costs_one_warm_runner_and_goes_to_the_oldest_run() -> Result<()> {
    each_place_costs_one(false).await
}

/// A plain job waits between two runs.
#[tokio::test]
async fn each_place_costs_one_warm_runner_with_a_plain_job_between_two_runs() -> Result<()> {
    each_place_costs_one(true).await
}
