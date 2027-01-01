//! A request that needs the room of several runners is placed within a bound on full
//! machines (#477): a platform that waited an hour for room keeps one machine, the one
//! closest to fitting, shut to the other platforms until its request is placed.
//!
//! The fleet is made up: two machines, `A` and `B`, of eight small places each, full of small
//! runners. A large request needs four places at once. So is the clock: [`Fleet::later`] moves
//! every time the rule reads into the past instead of waiting. It never moves 30 minutes
//! without a slice, unless a test means it, as the scheduler doesn't either.

use super::*;

const A: &str = HOST;
const B: &str = "10000000-0000-4000-8000-000000000002";
/// The pool of the small runners both machines are full of.
const SMALL: &str = "legacy-pool";
/// A pool whose runners need four small places, and its platform.
const LARGE: &str = "large";
const LARGE_PROFILE: &str = "40000000-0000-4000-8000-000000000021";
const HELD: &str = "machine_held_for_a_larger_request";
const NOBODY: [&str; 0] = [];

struct Fleet {
    database: Database,
}

impl Fleet {
    /// Both machines full of small runners that end.
    async fn full() -> Result<Self> {
        Self::with_persistent(0, 0).await
    }

    /// Both machines full; so many of the runners of `A` and `B` are persistent, and never end.
    async fn with_persistent(on_a: i64, on_b: i64) -> Result<Self> {
        let database = Database::ready().await?;
        configure_default(&database).await?;
        settle_fixture_placement(&database).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "UPDATE workload_intents SET status='admitted';
             UPDATE runner_pools SET max_count=50;
             INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,created_at,updated_at)
               VALUES ('{B}','Second fixture','macos','arm64','approved','active','verified',1,1);
             INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
               VALUES ('11000000-0000-4000-8000-000000000002','{B}',NULL,'Physical',1,1,1),
                      ('12000000-0000-4000-8000-000000000002','{B}','11000000-0000-4000-8000-000000000002','Docker VM',1,1,1);
             INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
               VALUES ('13000000-0000-4000-8000-000000000002','{B}','12000000-0000-4000-8000-000000000002','docker','linux','arm64','ready',1,1,1);
             UPDATE host_resource_domains SET cpu_millis=8000,memory_mib=8192,disk_bytes=8589934592
              WHERE host_id IN ('{A}','{B}');"
        )))
        .execute(&database.pool)
        .await?;
        configure_host(&database, B, TARGET).await?;
        let fleet = Self { database };
        fleet.pool(LARGE, LARGE_PROFILE, 4, "{}").await?;
        for (machine, persistent) in [(A, on_a), (B, on_b)] {
            fleet.fill(machine, persistent).await?;
        }
        Ok(fleet)
    }

    /// A pool whose runners each need `places` small places.
    async fn pool(&self, pool: &str, profile: &str, places: i64, config: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO runner_pools
               (id,installation_id,name,scope,labels,image,provider,providers,macos_runtime,max_count,created_at,updated_at)
               VALUES ('{pool}',1,'{pool}','repository','[\"self-hosted\"]','runner:fixture','docker','[\"docker\"]','native',50,1,1);
             INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('{pool}',10,1);
             INSERT INTO pool_execution_profiles
               (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,all_authorized_hosts,
                image,labels_json,config_json,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
               VALUES ('{profile}','{pool}','{pool}',1,'docker','linux','arm64','ephemeral',1,'runner:fixture',
                       '[\"self-hosted\"]','{config}',1000*{places},1024*{places},1073741824*{places},1,1);
             INSERT INTO profile_ci_targets (profile_id,target_id) VALUES ('{profile}','{TARGET}');"
        )))
        .execute(&self.database.pool)
        .await?;
        Ok(())
    }

    /// Eight small runners that run on `machine`, `persistent` of them persistent.
    async fn fill(&self, machine: &str, persistent: i64) -> Result<()> {
        let number = machine.chars().last().context("a machine's number")?;
        let n = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<8)";
        let id = |kind: &str| format!("'{kind}000000-0000-4000-8000-0000000{number}000'||i");
        let (intent, workload, placement) = (id("5a"), id("5b"), id("6a"));
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "{n} INSERT INTO fleet_operations
                 (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               SELECT {intent},'submit_workload','reconciler','fill',{intent},'hash','succeeded',1,1 FROM n;
             {n} INSERT INTO workload_intents
                 (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               SELECT {intent},{workload},1,'ci_runner','{SMALL}','{PROFILE}','{TARGET}',1,'admitted',1,1 FROM n;
             {n} INSERT INTO workload_placements
                 (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,
                  config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               SELECT {placement},{intent},{workload},1,'{machine}',b.id,h.epoch,1,'{TARGET}',
                      json_object('mode',CASE WHEN i<={persistent} THEN 'persistent' ELSE 'ephemeral' END),
                      1000,1024,1073741824,'running',1,1
                 FROM n JOIN fleet_hosts h ON h.id='{machine}'
                 JOIN host_backends b ON b.host_id=h.id AND b.runtime_kind='docker';
             INSERT INTO capacity_allocations
                 (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,
                  cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
               SELECT p.id||d.name,p.id,p.host_id,p.backend_id,p.host_epoch,d.id,1,1000,1024,1073741824,1,1
                 FROM workload_placements p JOIN host_resource_domains d ON d.host_id=p.host_id
                WHERE p.host_id='{machine}' AND p.state='running';"
        )))
        .execute(&self.database.pool)
        .await?;
        Ok(())
    }

    async fn run(&self, sql: String) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&self.database.pool)
            .await?;
        Ok(())
    }

    /// Asks for one runner of `pool`; answers the request.
    async fn ask(&self, pool: &str) -> Result<String> {
        self.ask_for(pool, TARGET).await
    }

    async fn ask_for(&self, pool: &str, target: &str) -> Result<String> {
        let (profile, revision): (String, i64) =
            sqlx::query_as("SELECT id,revision FROM pool_execution_profiles WHERE pool_id=?")
                .bind(pool)
                .fetch_one(&self.database.pool)
                .await?;
        let (key, workload) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let mut request = request_for(&key, &workload, pool, &profile, target)?;
        request.expected_profile_revision = Some(revision.try_into()?);
        let asked = FleetService::new(self.database.pool.clone())
            .submit_intent(&principal(), request)
            .await?;
        // The next request is a younger one.
        tokio::time::sleep(Duration::from_millis(3)).await;
        Ok(asked.operation_id.to_string())
    }

    /// Asks for one runner of `pool` that is older than any other request, and so is the
    /// first the scheduler tries.
    async fn ask_before_all(&self, pool: &str) -> Result<String> {
        let asked = self.ask(pool).await?;
        self.run(format!(
            "UPDATE workload_intents SET created_at=created_at-86400000 WHERE id='{asked}'"
        ))
        .await?;
        Ok(asked)
    }

    /// Asks for a fix sandbox on the platform of `pool`.
    async fn ask_for_a_sandbox(&self, pool: &str, profile: &str) -> Result<()> {
        self.run("UPDATE agent_runs SET status='running' WHERE id='legacy-fix'".to_owned())
            .await?;
        let workload = Uuid::new_v4().to_string();
        let mut sandbox = request_for("sandbox", &workload, pool, profile, TARGET)?;
        sandbox.kind = WorkloadKind::FixSandbox;
        sandbox.agent_run_id = Some("legacy-fix".to_owned());
        FleetService::new(self.database.pool.clone())
            .submit_intent(&Principal::FixAgent, sandbox)
            .await?;
        Ok(())
    }

    /// The request is given up as one that found no machine for ten minutes is.
    async fn times_out(&self, request: &str) -> Result<()> {
        let mut connection = self.database.pool.acquire().await?;
        let withdrawn = crate::fleet::service::withdraw_queued_in(
            &mut connection,
            request,
            "no_capacity",
            "No machine had room.",
        )
        .await?;
        assert!(withdrawn, "the request was queued");
        Ok(())
    }

    /// Runs a slice; answers who got a place in it and where, in order.
    async fn slice(&self) -> Result<Vec<String>> {
        self.slice_of(100).await
    }

    async fn slice_of(&self, limit: usize) -> Result<Vec<String>> {
        let before: i64 = sqlx::query_scalar("SELECT MAX(rowid) FROM workload_placements")
            .fetch_one(&self.database.pool)
            .await?;
        let report = FleetService::new(self.database.pool.clone())
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(limit)?)
            .await?;
        let placed: Vec<String> = sqlx::query_scalar(
            "SELECT CASE WHEN i.kind='fix_sandbox' THEN 'sandbox' WHEN i.pool_id=?1 THEN 'small' ELSE i.pool_id END
                    || '@' || CASE p.host_id WHEN ?2 THEN 'A' ELSE 'B' END
               FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
              WHERE p.rowid>?3 ORDER BY p.rowid",
        )
        .bind(SMALL)
        .bind(A)
        .bind(before)
        .fetch_all(&self.database.pool)
        .await?;
        assert_eq!(report.admitted, placed.len(), "what the slice reports");
        Ok(placed)
    }

    /// `count` small runners of `machine` end, and their places come back.
    async fn finish(&self, machine: &str, count: i64) -> Result<()> {
        let ended: Vec<String> = sqlx::query_scalar(
            "UPDATE workload_placements
                SET local_absence_proven_at=1,delayed_starts_excluded_at=1,state='cleaned'
              WHERE id IN (SELECT p.id FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
                            WHERE p.host_id=? AND i.pool_id=? AND p.state!='cleaned'
                              AND json_extract(p.config_snapshot_json,'$.mode')='ephemeral'
                            ORDER BY p.rowid LIMIT ?)
              RETURNING id",
        )
        .bind(machine)
        .bind(SMALL)
        .bind(count)
        .fetch_all(&self.database.pool)
        .await?;
        assert_eq!(i64::try_from(ended.len())?, count, "small runners to end");
        self.run(
            "UPDATE capacity_allocations SET state='released',released_at=1
              WHERE state!='released'
                AND placement_id IN (SELECT id FROM workload_placements WHERE state='cleaned')"
                .to_owned(),
        )
        .await
    }

    async fn has_waits(&self) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='fleet_room_waits')",
        )
        .fetch_one(&self.database.pool)
        .await?)
    }

    /// The made-up clock moves on.
    async fn later(&self, minutes: i64) -> Result<()> {
        let millis = minutes * 60_000;
        self.run(format!(
            "UPDATE workload_intents SET created_at=created_at-{millis}"
        ))
        .await?;
        if self.has_waits().await? {
            self.run(format!(
                "UPDATE fleet_room_waits SET waiting_since=waiting_since-{millis},seen_at=seen_at-{millis}"
            ))
            .await?;
        }
        Ok(())
    }

    /// An hour in which no place comes back, with a slice every 20 minutes.
    async fn an_hour_passes(&self) -> Result<()> {
        for _ in 0..3 {
            self.later(20).await?;
            assert_eq!(self.slice().await?, NOBODY, "the machines are full");
        }
        Ok(())
    }

    /// Whether the platform of `pool` is recorded as waiting for room.
    async fn waits(&self, pool: &str) -> Result<bool> {
        if !self.has_waits().await? {
            return Ok(false);
        }
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM fleet_room_waits WHERE pool_id=?)")
                .bind(pool)
                .fetch_one(&self.database.pool)
                .await?,
        )
    }

    /// Each machine that is held, and for which pool.
    async fn held(&self) -> Result<Vec<String>> {
        if !self.has_waits().await? {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_scalar(
            "SELECT pool_id || '@' || CASE held_host_id WHEN ? THEN 'A' ELSE 'B' END
               FROM fleet_room_waits WHERE held_host_id IS NOT NULL",
        )
        .bind(A)
        .fetch_all(&self.database.pool)
        .await?)
    }

    /// Why the request waits, as its two rows say.
    async fn reason(&self, request: &str) -> Result<String> {
        let (intent, operation): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT i.reason_code,o.reason_code
               FROM workload_intents i JOIN fleet_operations o ON o.id=i.id WHERE i.id=?",
        )
        .bind(request)
        .fetch_one(&self.database.pool)
        .await?;
        assert_eq!(intent, operation);
        intent.context("the request has a reason to wait")
    }

    async fn close(self) -> Result<()> {
        self.database.close().await
    }
}

/// The issue: one small runner ends at a time and the next small request takes its place, so
/// the large one never fits. For an hour that stays so. From then on the places of one machine
/// are kept, and the large request is placed with the fourth of them, no sooner and no later.
/// After that the machine takes small requests again.
#[tokio::test]
async fn a_large_request_is_placed_an_hour_and_four_ended_runners_later() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    for _ in 0..14 {
        fleet.ask(SMALL).await?;
    }
    assert_eq!(fleet.slice().await?, NOBODY, "both machines are full");

    let mut placed = Vec::new();
    // Ten minutes apart; the sixth pass is 57 minutes after the first refusal, the next 60.
    for minutes in [10, 10, 10, 10, 10, 7, 3, 10, 10, 10, 10] {
        fleet.later(minutes).await?;
        fleet.finish(A, 1).await?;
        placed.push(fleet.slice().await?.join(" "));
    }
    let within_the_hour = ["small@A"; 6];
    let kept_until_it_fits = ["", "", "", "large@A"];
    assert_eq!(
        placed,
        [&within_the_hour[..], &kept_until_it_fits, &["small@A"]].concat()
    );
    fleet.close().await
}

/// Only the machine that lacks the least is held, and the other goes on as before. When the
/// other comes closer, it is held instead.
#[tokio::test]
async fn one_machine_is_held_the_one_closest_to_fitting() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    for _ in 0..4 {
        fleet.ask(SMALL).await?;
    }
    fleet.finish(A, 1).await?;
    fleet.finish(B, 2).await?;
    assert_eq!(fleet.slice().await?, ["small@A"]);
    assert_eq!(fleet.held().await?, ["large@B"]);

    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice().await?, ["small@B", "small@B"]);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    fleet.close().await
}

/// `A` has more CPU free, but its memory budget was lowered below what its runners have.
#[tokio::test]
async fn what_a_machine_lacks_most_decides_how_close_it_is() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.finish(A, 3).await?;
    fleet
        .run(format!(
            "UPDATE host_resource_domains SET memory_mib=4608
              WHERE host_id='{A}' AND parent_domain_id IS NULL"
        ))
        .await?;
    fleet.finish(B, 2).await?;
    let small = fleet.ask(SMALL).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@B"]);
    assert_eq!(fleet.reason(&small).await?, HELD);
    fleet.close().await
}

/// Two platforms waited their hour: the one that waited longer holds a machine, the other
/// holds one only once the first is served.
#[tokio::test]
async fn of_two_waiting_platforms_the_older_holds_and_the_other_after_it() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .pool("younger", "40000000-0000-4000-8000-000000000022", 4, "{}")
        .await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.later(5).await?;
    fleet.ask("younger").await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    for _ in 0..3 {
        fleet.ask(SMALL).await?;
    }
    fleet.finish(A, 1).await?;
    fleet.finish(B, 1).await?;
    assert_eq!(fleet.slice().await?, ["small@B"]);
    assert_eq!(fleet.held().await?, ["large@A"]);

    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    assert_eq!(fleet.held().await?, ["younger@A"], "in the same slice");
    fleet.finish(B, 4).await?;
    assert_eq!(fleet.slice().await?, ["younger@B"]);
    assert_eq!(fleet.held().await?, NOBODY);
    fleet.close().await
}

/// Room can come back while a slice runs, here as the first small request is told why it
/// waits. The held platform then gets its place from the scan itself, and the next platform's
/// machine is held before the scan goes on: the place left there is not for a small request.
#[tokio::test]
async fn a_platform_placed_by_the_scan_hands_the_hold_on_in_the_same_slice() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .pool("younger", "40000000-0000-4000-8000-000000000022", 4, "{}")
        .await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.later(5).await?;
    fleet.ask("younger").await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    let first = fleet.ask_before_all(SMALL).await?;
    let next = fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    // Three more places of `A` and one of `B` come back.
    let mut ending = Vec::new();
    for (machine, count) in [(A, 3), (B, 1)] {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT p.id FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
              WHERE p.host_id=? AND i.pool_id=? AND p.state='running' ORDER BY p.rowid LIMIT ?",
        )
        .bind(machine)
        .bind(SMALL)
        .bind(count)
        .fetch_all(&fleet.database.pool)
        .await?;
        ending.extend(ids);
    }
    let ending = format!("'{}'", ending.join("','"));
    fleet
        .run(format!(
            "CREATE TRIGGER room_comes_back AFTER UPDATE OF reason_code ON workload_intents
               WHEN NEW.id='{first}'
             BEGIN
               UPDATE workload_placements
                  SET local_absence_proven_at=1,delayed_starts_excluded_at=1,state='cleaned'
                WHERE id IN ({ending});
               UPDATE capacity_allocations SET state='released',released_at=1
                WHERE state!='released' AND placement_id IN ({ending});
             END;"
        ))
        .await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    let running: Vec<(String, i64)> = sqlx::query_as(
        "SELECT p.host_id,COUNT(*) FROM workload_placements p
           JOIN workload_intents i ON i.id=p.intent_id
          WHERE i.pool_id=? AND p.state='running' GROUP BY p.host_id ORDER BY p.host_id",
    )
    .bind(SMALL)
    .fetch_all(&fleet.database.pool)
    .await?;
    assert_eq!(
        running,
        [(A.to_owned(), 4), (B.to_owned(), 7)],
        "room came back"
    );
    assert_eq!(fleet.held().await?, ["younger@B"]);
    assert_eq!(fleet.reason(&next).await?, HELD);
    fleet.close().await
}

/// The older platform can't be served by waiting: no machine is held for it, and it doesn't
/// keep the younger one from its turn.
#[tokio::test]
async fn a_platform_no_machine_can_be_held_for_is_passed_over() -> Result<()> {
    for (what, change) in [
        (
            "larger than any machine",
            "UPDATE pool_execution_profiles SET cpu_millis=9000 WHERE pool_id='large'",
        ),
        (
            "its pool is paused",
            "UPDATE runner_pools SET paused=1 WHERE id='large'",
        ),
        (
            "its pool is at its maximum",
            "UPDATE runner_pools SET max_count=0 WHERE id='large'",
        ),
    ] {
        let fleet = Fleet::full().await?;
        fleet
            .pool("younger", "40000000-0000-4000-8000-000000000022", 4, "{}")
            .await?;
        fleet.ask(LARGE).await?;
        assert_eq!(fleet.slice().await?, NOBODY);
        fleet.run(change.to_owned()).await?;
        fleet.later(5).await?;
        fleet.ask("younger").await?;
        assert_eq!(fleet.slice().await?, NOBODY);
        fleet.an_hour_passes().await?;
        fleet.ask(SMALL).await?;
        fleet.finish(A, 1).await?;
        assert_eq!(fleet.slice().await?, NOBODY, "{what}");
        assert_eq!(fleet.held().await?, ["younger@A"], "{what}");
        fleet.finish(A, 3).await?;
        assert_eq!(fleet.slice().await?, ["younger@A"], "{what}");
        fleet.close().await?;
    }
    Ok(())
}

/// Room for the large request on the other machine ends the hold at once: the held machine
/// takes a small request in the same slice.
#[tokio::test]
async fn nothing_is_held_when_the_large_request_fits_another_machine() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY, "the machine is held");
    fleet.finish(B, 4).await?;
    assert_eq!(fleet.slice().await?, ["large@B", "small@A"]);
    assert_eq!(fleet.held().await?, NOBODY);
    assert!(!fleet.waits(LARGE).await?);
    fleet.close().await
}

/// An admission ends the platform's wait, and its next request waits an hour of its own.
#[tokio::test]
async fn a_platform_that_got_a_place_waits_a_new_hour() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert!(fleet.waits(LARGE).await?, "its wait began");
    fleet.later(25).await?;
    fleet.finish(A, 4).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    assert!(!fleet.waits(LARGE).await?, "its wait is over");

    // Of two requests one gets a place; the wait of the other begins in the same slice.
    fleet.ask(LARGE).await?;
    fleet.ask(LARGE).await?;
    fleet.finish(B, 4).await?;
    assert_eq!(fleet.slice().await?, ["large@B"]);
    assert!(fleet.waits(LARGE).await?, "the next wait began");
    for _ in 0..2 {
        fleet.later(25).await?;
        assert_eq!(fleet.slice().await?, NOBODY);
    }
    // 75 minutes after the first refusal, 50 after the last place.
    fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, ["small@A"]);
    fleet.later(10).await?;
    fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.close().await
}

/// A platform that asked for nothing for more than 30 minutes waits from the start again, also
/// when it asks before the next slice.
#[tokio::test]
async fn a_platform_that_was_quiet_waits_a_new_hour() -> Result<()> {
    let fleet = Fleet::full().await?;
    let request = fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    for _ in 0..2 {
        fleet.later(20).await?;
        assert_eq!(fleet.slice().await?, NOBODY);
    }
    fleet.times_out(&request).await?;
    fleet.later(31).await?;
    fleet.ask(LARGE).await?;
    // 71, 91, 111 and 130 minutes after the first refusal; 0, 20, 40 and 59 after the new one.
    for minutes in [0, 20, 20, 19] {
        fleet.later(minutes).await?;
        fleet.ask(SMALL).await?;
        fleet.finish(A, 1).await?;
        assert_eq!(fleet.slice().await?, ["small@A"]);
    }
    fleet.later(1).await?;
    fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.close().await
}

/// The room persistent runners have never comes back. A machine that could only take the large
/// request without them is not held, however much of it is free.
#[tokio::test]
async fn room_of_persistent_runners_is_not_waited_for() -> Result<()> {
    let fleet = Fleet::with_persistent(5, 4).await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    for _ in 0..3 {
        fleet.ask(SMALL).await?;
    }
    fleet.finish(A, 2).await?;
    fleet.finish(B, 1).await?;
    assert_eq!(fleet.slice().await?, ["small@A", "small@A"]);
    assert_eq!(fleet.held().await?, ["large@B"]);
    fleet.finish(B, 3).await?;
    assert_eq!(fleet.slice().await?, ["large@B"]);
    fleet.close().await?;

    let fleet = Fleet::with_persistent(5, 5).await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.ask(SMALL).await?;
    fleet.finish(B, 1).await?;
    assert_eq!(fleet.slice().await?, ["small@B"]);
    assert_eq!(fleet.held().await?, NOBODY, "neither can ever take it");
    fleet.close().await
}

/// A small request says that a hold is why it waits when the held machine would have taken it,
/// whatever the other machines say. Each other reason stays true where it was.
#[tokio::test]
async fn a_request_that_only_the_hold_keeps_waiting_says_so() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .pool("younger", "40000000-0000-4000-8000-000000000022", 4, "{}")
        .await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    let small = fleet.ask(SMALL).await?;
    let younger = fleet.ask("younger").await?;
    fleet.finish(A, 2).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&small).await?, HELD, "the other one is full");
    assert_eq!(
        fleet.reason(&younger).await?,
        "child_resource_exhausted",
        "the held machine has no room for it either"
    );

    fleet.finish(B, 1).await?;
    fleet
        .run(format!(
            "UPDATE fleet_hosts SET max_pending_prepares=1 WHERE id='{B}';
             UPDATE workload_placements SET state='preparing'
              WHERE id=(SELECT MIN(id) FROM workload_placements WHERE host_id='{B}' AND state='running');"
        ))
        .await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&small).await?, "machines_busy_preparing");

    fleet
        .run(format!(
            "UPDATE runner_pools SET max_count=1 WHERE id='{SMALL}'"
        ))
        .await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&small).await?, "pool_capacity_exhausted");
    fleet.close().await
}

/// Requests that wait for a hold, pass after pass, need no write lock (#395), also when it is
/// time to note that the large request still waits: that is left for a later slice.
#[tokio::test]
async fn a_slice_over_work_a_hold_keeps_waiting_needs_no_write_lock() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    for _ in 0..3 {
        fleet.ask(SMALL).await?;
    }
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.later(2).await?;

    let other = fleet.database.open_pool().await?;
    let held = other.begin_with("BEGIN IMMEDIATE").await?;
    let placed = tokio::time::timeout(Duration::from_secs(2), fleet.slice())
        .await
        .map_err(|_| anyhow::anyhow!("the slice waited for the write lock another writer holds"))?;
    held.rollback().await?;
    assert_eq!(placed?, NOBODY);
    other.close().await;

    assert_eq!(fleet.slice().await?, NOBODY);
    let seen: i64 =
        sqlx::query_scalar("SELECT seen_at FROM fleet_room_waits WHERE pool_id='large'")
            .fetch_one(&fleet.database.pool)
            .await?;
    assert!(now_millis() - seen < 60_000, "noted in the next slice");
    fleet.close().await
}

/// A request refused before the upgrade has its reason already, so nothing about it changes;
/// its wait begins all the same.
#[tokio::test]
async fn the_wait_of_a_request_that_was_refused_before_begins() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    for _ in 0..2 {
        assert_eq!(fleet.slice().await?, NOBODY);
    }
    if fleet.has_waits().await? {
        fleet.run("DELETE FROM fleet_room_waits".to_owned()).await?;
    }
    assert_eq!(fleet.slice().await?, NOBODY);
    assert!(fleet.waits(LARGE).await?);
    fleet.close().await
}

/// `B` is tried last and can't confirm its runtime, which is the reason the request shows. It
/// was refused for room on `A`, so it waits for room; and `B`, with more room than `A`, is not
/// held for a request it can't take.
#[tokio::test]
async fn a_refusal_for_room_counts_and_a_machine_that_can_not_take_it_does_not() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .run(format!(
            "UPDATE host_backends SET capabilities_json='{{}}' WHERE host_id='{B}'"
        ))
        .await?;
    let large = fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&large).await?, "capability_unverified");
    assert!(fleet.waits(LARGE).await?);
    fleet.an_hour_passes().await?;
    fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    fleet.finish(B, 5).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.close().await
}

/// A fix sandbox is no runner of a pool: a held machine takes it, and neither its refusal nor
/// its place says anything about the wait of its platform's runners.
#[tokio::test]
async fn a_fix_sandbox_is_not_held_back_and_is_no_wait() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.ask(SMALL).await?;
    fleet.ask_for_a_sandbox(SMALL, PROFILE).await?;
    fleet.finish(A, 2).await?;
    assert_eq!(fleet.slice().await?, ["sandbox@A"]);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.close().await?;

    let fleet = Fleet::full().await?;
    fleet.ask_for_a_sandbox(LARGE, LARGE_PROFILE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert!(!fleet.waits(LARGE).await?, "no runner waits");
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert!(fleet.waits(LARGE).await?);
    // The pool is at its maximum, which a fix sandbox doesn't count against.
    fleet
        .run("UPDATE runner_pools SET max_count=0 WHERE id='large'".to_owned())
        .await?;
    fleet.finish(A, 4).await?;
    assert_eq!(fleet.slice().await?, ["sandbox@A"]);
    assert!(fleet.waits(LARGE).await?, "the runner still waits");
    fleet.close().await
}

/// Runners of an interactive platform are runners like any other.
#[tokio::test]
async fn an_interactive_platform_is_held_back_as_well() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .run(format!(
            "UPDATE pool_execution_profiles SET requires_interactive=1 WHERE id='{PROFILE}';
             UPDATE host_target_grants SET allow_interactive=1;
             INSERT INTO host_sessions
               (id,host_id,session_key,os_user_id,helper_state,authorized,max_jobs,last_seen_at)
               VALUES ('{SESSION}','{A}','fixture-session','fixture-user','ready',1,8,{});
             INSERT INTO host_session_target_grants (session_id,target_id) VALUES ('{SESSION}','{TARGET}');",
            now_millis()
        ))
        .await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    let small = fleet.ask(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&small).await?, HELD);
    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, ["small@A"], "nothing else kept it");
    fleet.close().await
}

/// A pool that is first on shared machines (#461) gets no place on the held machine, and the
/// wait for room is served before a platform whose turn is due there, however old its request.
#[tokio::test]
async fn the_wait_for_room_comes_before_the_first_pool_and_a_due_turn() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet
        .pool(
            "first",
            "40000000-0000-4000-8000-000000000023",
            1,
            r#"{"first_on_shared_machines":true}"#,
        )
        .await?;
    fleet
        .pool("turn", "40000000-0000-4000-8000-000000000024", 1, "{}")
        .await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    let first = fleet.ask("first").await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.reason(&first).await?, HELD);

    fleet.ask_before_all("turn").await?;
    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    // Without a wait for room the order is the one of #461.
    fleet.finish(B, 2).await?;
    assert_eq!(fleet.slice().await?, ["turn@B", "first@B"]);
    fleet.close().await
}

/// A request is given up after ten minutes and its pool asks again a while later. The machine
/// stays shut in between, and its room is there for the new request.
#[tokio::test]
async fn a_hold_outlives_the_time_until_the_pool_asks_again() -> Result<()> {
    let fleet = Fleet::full().await?;
    let request = fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    for _ in 0..3 {
        fleet.ask(SMALL).await?;
    }
    fleet.finish(A, 2).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.times_out(&request).await?;
    for _ in 0..2 {
        fleet.later(2).await?;
        assert_eq!(fleet.slice().await?, NOBODY, "nobody asks for it");
    }
    fleet.ask(LARGE).await?;
    fleet.finish(A, 2).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    fleet.close().await
}

/// When nobody asks again, the machine is open after a while, and before the 30 minutes after
/// which the wait itself is forgotten. A request whose runner is gone asks for nothing.
#[tokio::test]
async fn a_hold_ends_when_nobody_asks_again() -> Result<()> {
    for what in ["given up", "its runner is gone"] {
        let fleet = Fleet::full().await?;
        let request = fleet.ask(LARGE).await?;
        assert_eq!(fleet.slice().await?, NOBODY);
        fleet.an_hour_passes().await?;
        fleet.ask(SMALL).await?;
        fleet.finish(A, 1).await?;
        assert_eq!(fleet.slice().await?, NOBODY, "{what}");
        if what == "given up" {
            fleet.times_out(&request).await?;
        } else {
            let runner: String =
                sqlx::query_scalar("SELECT workload_id FROM workload_intents WHERE id=?")
                    .bind(&request)
                    .fetch_one(&fleet.database.pool)
                    .await?;
            super::runner(&fleet.database.pool, &runner, "deleted").await?;
        }
        let mut placed = Vec::new();
        for _ in 0..7 {
            fleet.later(4).await?;
            placed.push(fleet.slice().await?.join(" "));
        }
        assert_eq!(placed[0], "", "{what}: shut after 4 minutes");
        assert_eq!(placed.concat(), "small@A", "{what}: open within 28");
        fleet.close().await?;
    }
    Ok(())
}

/// The machine fits the large request but still prepares another runner. Its room is kept, so
/// the large request, not the older small one, has it when the prepare ends.
#[tokio::test]
async fn a_machine_with_room_that_is_still_preparing_is_held() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.finish(A, 4).await?;
    fleet
        .run(format!(
            "UPDATE fleet_hosts SET max_pending_prepares=1 WHERE id='{A}';
             UPDATE workload_placements SET state='preparing'
              WHERE id=(SELECT MIN(id) FROM workload_placements WHERE host_id='{A}' AND state='running');"
        ))
        .await?;
    let small = fleet.ask_before_all(SMALL).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);
    assert_eq!(fleet.reason(&small).await?, HELD);
    fleet
        .run("UPDATE workload_placements SET state='running' WHERE state='preparing'".to_owned())
        .await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    fleet.close().await
}

/// The platform's oldest request was made for an earlier version of it and finds no place. The
/// next one decides which machine is held, and is placed.
#[tokio::test]
async fn an_outdated_request_does_not_speak_for_its_platform() -> Result<()> {
    let fleet = Fleet::full().await?;
    let outdated = fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet
        .run("UPDATE pool_execution_profiles SET revision=2 WHERE pool_id='large'".to_owned())
        .await?;
    fleet.ask(LARGE).await?;
    fleet.an_hour_passes().await?;
    fleet.ask_before_all(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    assert_eq!(fleet.reason(&outdated).await?, "stale_profile_revision");
    fleet.close().await
}

/// The platform has requests for two repositories that different machines serve. Which of them
/// is the older changes when one is asked for again; the machine that gathered more room stays
/// the held one.
#[tokio::test]
async fn a_request_asked_again_does_not_move_the_hold_to_a_fuller_machine() -> Result<()> {
    const ON_B: &str = "30000000-0000-4000-8000-000000000003";
    let fleet = Fleet::full().await?;
    fleet
        .run(format!(
            "INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
               VALUES ('{ON_B}','github_repository','github:2:11',2,11);
             INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('large',11,1);
             INSERT INTO profile_ci_targets (profile_id,target_id) VALUES ('{LARGE_PROFILE}','{ON_B}');
             UPDATE host_target_grants SET allow_schedule=0 WHERE host_id='{B}';
             INSERT INTO host_target_grants (host_id,target_id,allow_schedule,revision) VALUES ('{B}','{ON_B}',1,1);"
        ))
        .await?;
    let on_a = fleet.ask(LARGE).await?;
    fleet.ask_for(LARGE, ON_B).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.ask(SMALL).await?;
    fleet.finish(A, 2).await?;
    fleet.finish(B, 1).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);

    fleet.times_out(&on_a).await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    assert_eq!(fleet.held().await?, ["large@A"]);
    fleet.finish(A, 2).await?;
    assert_eq!(fleet.slice().await?, ["large@A"]);
    fleet.close().await
}

/// A slice looks at so many requests and no more. The large one has its hold and its turn also
/// when it is not among them.
#[tokio::test]
async fn a_request_outside_the_slice_has_its_hold_and_its_turn() -> Result<()> {
    let fleet = Fleet::full().await?;
    fleet.ask(LARGE).await?;
    assert_eq!(fleet.slice().await?, NOBODY);
    fleet.an_hour_passes().await?;
    fleet.ask_before_all(SMALL).await?;
    fleet.finish(A, 1).await?;
    assert_eq!(fleet.slice_of(1).await?, NOBODY);
    fleet.finish(A, 3).await?;
    assert_eq!(fleet.slice_of(1).await?, ["large@A"]);
    fleet.close().await
}
