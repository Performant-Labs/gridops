//! `DELETE /api/v1/runner-pools/{pool_id}` for a pool with a long fleet
//! history (#402): asked twice at once, asked by a client that goes away,
//! asked while a workload is live, and what else may reach a pool while it is
//! being deleted. How the rows go is in `gridops-core`'s `pool_delete` tests.
//!
//! The API answers `200` once the pool is gone and `202` while a deletion is
//! still running.

use super::{placement::eventually, *};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[path = "../../../gridops-core/tests/support/pool_history.rs"]
#[allow(dead_code)] // Some of it is for `gridops-core`'s own tests only.
mod pool_history;
use pool_history::{History, live_placement, pool_rows, seed_host, seed_live_workload, seed_pool};

const POOL: &str = "doomed";

/// Long enough to take many batches.
const LONG: History = History {
    placements: 1_500,
    pool_events: 3_000,
    first_placement_events: 0,
};

/// A pool as the one in the issue: six placements.
const SMALL: History = History {
    placements: 6,
    pool_events: 20,
    first_placement_events: 0,
};

/// A pool with a long history that is already `deleting`, as an earlier
/// version could leave one, and that the fixture's user may administer.
async fn seed_deleting_pool(f: &Fixture) -> Result<()> {
    seed_administered_pool(f, LONG, true).await
}

/// A pool with `history` that the fixture's user may administer.
async fn seed_administered_pool(f: &Fixture, history: History, deleting: bool) -> Result<()> {
    seed_host(&f.database).await?;
    sqlx::query(
        "INSERT INTO user_installations (user_id,installation_id,permission,created_at)
         VALUES ('fleet-user',42,'admin',1)",
    )
    .execute(&f.database)
    .await?;
    seed_pool(&f.database, POOL, history, deleting).await
}

/// The pool's `(state, paused)`.
async fn pool_state(f: &Fixture) -> Result<(String, bool)> {
    Ok(
        sqlx::query_as("SELECT state,paused FROM runner_pools WHERE id=?")
            .bind(POOL)
            .fetch_one(&f.database)
            .await?,
    )
}

fn delete(f: &Fixture) -> reqwest::RequestBuilder {
    f.client
        .delete(format!("{}/api/v1/runner-pools/{POOL}", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
}

async fn total_rows(f: &Fixture) -> Result<i64> {
    Ok(pool_rows(&f.database, POOL)
        .await?
        .iter()
        .map(|(_, rows)| rows)
        .sum())
}

async fn pool_exists(f: &Fixture) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=?)")
            .bind(POOL)
            .fetch_one(&f.database)
            .await?,
    )
}

/// How many times the pool's deletion was audited, once it has been.
async fn audited_deletions(f: &Fixture) -> Result<i64> {
    eventually("the deletion's audit event", || async {
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_events WHERE action='runner_pool.deleted' AND target_id=?",
        )
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
        Ok((audited > 0).then_some(audited))
    })
    .await
}

/// A pool left `deleting` stays as it is when a new version starts: deleting
/// it takes a new request. Two such requests at once both end without a
/// server error, and the pool is deleted, and audited, once.
#[tokio::test]
async fn two_delete_requests_at_once_delete_a_pool_left_deleting_once() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.stop()?;
    seed_deleting_pool(&f).await?;
    let before = pool_rows(&f.database, POOL).await?;
    f.start_again().await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        pool_rows(&f.database, POOL).await?,
        before,
        "starting the API must not start deleting a pool"
    );

    let (one, two) = tokio::join!(delete(&f).send(), delete(&f).send());
    let statuses = [one?.status(), two?.status()];
    assert!(
        statuses.iter().any(StatusCode::is_success)
            && !statuses.iter().any(StatusCode::is_server_error),
        "the two requests were answered {statuses:?}"
    );
    eventually("the pool to be deleted", || async {
        Ok((!pool_exists(&f).await?).then_some(()))
    })
    .await?;
    assert_eq!(total_rows(&f).await?, 0, "history left without its pool");
    assert_eq!(
        audited_deletions(&f).await?,
        1,
        "the second request ({statuses:?}) did the deletion again"
    );
    Ok(())
}

/// The deletion goes on when the client that asked goes away: a request made
/// meanwhile only reports it, and the pool goes without being asked again.
#[tokio::test]
async fn a_deletion_goes_on_when_its_client_goes_away() -> Result<()> {
    let f = Fixture::new().await?;
    seed_deleting_pool(&f).await?;
    let before = total_rows(&f).await?;

    let request = tokio::spawn(delete(&f).send());
    eventually("part of the history to be deleted", || async {
        // The pool still being there after the count makes the count a part.
        let rows = total_rows(&f).await?;
        if !pool_exists(&f).await? {
            bail!("the pool and its {before} rows were deleted in one step, so a cut-off request keeps no progress");
        }
        Ok((rows < before).then_some(()))
    })
    .await?;
    request.abort();

    let answer = delete(&f).send().await?;
    assert_eq!(answer.status(), StatusCode::ACCEPTED);
    assert_eq!(
        answer.json::<Value>().await?,
        json!({"ok": true, "deleting": true})
    );
    eventually("the pool to be deleted", || async {
        Ok((!pool_exists(&f).await?).then_some(()))
    })
    .await?;
    assert_eq!(total_rows(&f).await?, 0, "history left without its pool");
    assert_eq!(audited_deletions(&f).await?, 1);
    Ok(())
}

/// A pool with a workload on a machine is refused with nothing changed, not
/// even marked, and the refusal does not stand in the way of deleting it once
/// the workload has ended.
#[tokio::test]
async fn a_pool_with_a_live_workload_is_refused_and_can_be_deleted_once_it_ends() -> Result<()> {
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, false).await?;
    seed_live_workload(&f.database, POOL).await?;
    let before = pool_rows(&f.database, POOL).await?;

    let answer = delete(&f).send().await?;
    assert_eq!(answer.status(), StatusCode::CONFLICT);
    let body = answer.text().await?;
    assert!(body.contains("Scale it to zero"), "{body}");
    assert_eq!(pool_rows(&f.database, POOL).await?, before);
    assert_eq!(pool_state(&f).await?, ("active".to_owned(), false));

    sqlx::query(
        "UPDATE workload_placements SET state='cleaned',local_absence_proven_at=4,delayed_starts_excluded_at=4 WHERE id=?",
    )
    .bind(live_placement(POOL))
    .execute(&f.database)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=4 WHERE placement_id=?",
    )
    .bind(live_placement(POOL))
    .execute(&f.database)
    .await?;
    let answer = delete(&f).send().await?;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.json::<Value>().await?, json!({"ok": true}));
    assert!(!pool_exists(&f).await?);
    assert_eq!(total_rows(&f).await?, 0, "history left without its pool");
    assert_eq!(audited_deletions(&f).await?, 1);
    Ok(())
}

/// A pool already `deleting` (an earlier deletion stopped at a workload)
/// can't be scaled, so its refusal says to repeat the delete once the
/// workload has ended, and the pool stays `deleting` with its workload's rows.
#[tokio::test]
async fn a_pool_being_deleted_with_a_live_workload_is_told_to_repeat_the_delete() -> Result<()> {
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, true).await?;
    seed_live_workload(&f.database, POOL).await?;
    let before = pool_rows(&f.database, POOL).await?;

    let answer = delete(&f).send().await?;
    assert_eq!(answer.status(), StatusCode::CONFLICT);
    let body = answer.text().await?;
    assert!(
        body.contains("A workload is still running")
            && body.contains("Send the same delete again")
            && !body.contains("Scale it to zero"),
        "{body}"
    );
    assert_eq!(pool_rows(&f.database, POOL).await?, before);
    assert_eq!(pool_state(&f).await?, ("deleting".to_owned(), true));
    Ok(())
}

/// GitHub can report, while a pool is being deleted, that its repository or
/// installation went away. None of that takes the pool out of `deleting`,
/// where the reconciler would load it again and edits and actions would be let
/// through.
#[tokio::test]
async fn a_webhook_about_a_pool_being_deleted_leaves_it_deleting() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.stop()?;
    seed_administered_pool(&f, SMALL, true).await?;
    let version = "SELECT configuration_version FROM runner_pools WHERE id=?";
    let before: i64 = sqlx::query_scalar(version)
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
    let deliveries = [
        (
            "installation",
            "suspend",
            json!({"action": "suspend", "installation": {
                "id": 42, "account": {"id": 42, "login": "fixture", "type": "Organization"},
                "target_type": "Organization", "repository_selection": "selected",
                "suspended_at": "2026-01-01T00:00:00Z",
            }}),
        ),
        (
            "installation",
            "deleted",
            json!({"action": "deleted", "installation": {"id": 42}}),
        ),
        (
            "installation_repositories",
            "removed",
            json!({"action": "removed", "installation": {"id": 42},
                "repositories_removed": [{"id": 420, "full_name": "fixture/history"}]}),
        ),
    ];
    // Recorded by the API that stopped; the next one's first sweep takes them.
    let received_at = gridops_core::now_millis() - 3_600_000;
    for ((event, action, payload), order) in deliveries.iter().zip(0_i64..) {
        sqlx::query(
            "INSERT INTO webhook_deliveries
               (id,event,action,installation_id,signature_valid,status,payload,received_at)
             VALUES (?1 || '-' || ?2,?1,?2,42,1,'received',?3,?4)",
        )
        .bind(event)
        .bind(action)
        .bind(payload.to_string())
        .bind(received_at + order)
        .execute(&f.database)
        .await?;
    }
    f.start_again().await?;
    eventually("the three deliveries to be processed", || async {
        let processed: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM webhook_deliveries WHERE status='processed'")
                .fetch_one(&f.database)
                .await?;
        Ok((processed == 3).then_some(()))
    })
    .await?;

    assert_eq!(pool_state(&f).await?, ("deleting".to_owned(), true));
    let after: i64 = sqlx::query_scalar(version)
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
    assert_eq!(
        after,
        before + 1,
        "the repository's removal reached the pool"
    );
    Ok(())
}

/// Nothing starts work for a pool that is being deleted, so no action takes
/// it out of `deleting` or unpauses it, and no edit changes it: each is
/// refused as a conflict.
#[tokio::test]
async fn a_pool_being_deleted_cannot_be_put_back_to_work() -> Result<()> {
    let f = Fixture::new().await?;
    seed_deleting_pool(&f).await?;
    let mut answers = Vec::new();
    for action in ["pause", "resume", "retry", "scale", "reconcile"] {
        let status = f
            .client
            .post(format!("{}/api/v1/runner-pools/{POOL}/action", f.origin))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({"action": action, "desiredCount": 1}))
            .send()
            .await?
            .status();
        let (state, paused): (String, bool) =
            sqlx::query_as("SELECT state,paused FROM runner_pools WHERE id=?")
                .bind(POOL)
                .fetch_one(&f.database)
                .await?;
        answers.push((action, status.as_u16(), state, paused));
        // Each action is judged on its own.
        sqlx::query("UPDATE runner_pools SET state='deleting',paused=1 WHERE id=?")
            .bind(POOL)
            .execute(&f.database)
            .await?;
    }
    let edit = f
        .client
        .put(format!("{}/api/v1/runner-pools/{POOL}", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(&json!({
            "installationId": 42, "name": "renamed", "scope": "organization", "mode": "ephemeral",
            "provider": "tart", "providers": ["tart"], "labels": [],
            "image": "acme-xcode-26", "tartImage": "acme-xcode-26",
            "desiredCount": 1, "minCount": 0, "maxCount": 2, "autoscalingEnabled": false,
            "queueScaleFactor": 1, "idleTimeoutMinutes": 5, "cpuLimit": 4, "memoryLimitMb": 8192,
            "runnerGroupId": 1,
        }))
        .send()
        .await?
        .status();
    let (state, paused) = pool_state(&f).await?;
    answers.push(("edit", edit.as_u16(), state, paused));
    let refused = |action| (action, 409, "deleting".to_owned(), true);
    assert_eq!(
        answers,
        [
            refused("pause"),
            refused("resume"),
            refused("retry"),
            refused("scale"),
            refused("reconcile"),
            refused("edit"),
        ],
        "(action, answer, the pool's state after it, paused)"
    );
    Ok(())
}

async fn enable_builtin_host(f: &Fixture) -> Result<()> {
    sqlx::query("INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES (?,'true',1)")
        .bind(gridops_core::builtin_host::SETTING_KEY)
        .execute(&f.database)
        .await?;
    Ok(())
}

/// A runner an interrupted deletion has not reached yet stays as it is: no
/// action that starts it is taken.
#[tokio::test]
async fn a_pool_being_deleted_starts_none_of_its_runners() -> Result<()> {
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, true).await?;
    enable_builtin_host(&f).await?;
    sqlx::query(
        "INSERT INTO runners (id,pool_id,name,status,container_id,ephemeral,created_at,updated_at)
         VALUES ('kept-runner',?,'kept-runner','stopped','ctr-kept',0,1,1)",
    )
    .bind(POOL)
    .execute(&f.database)
    .await?;
    for action in ["start", "resume", "restart"] {
        let answer = f
            .client
            .post(format!("{}/api/v1/runners/kept-runner/action", f.origin))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({"action": action}))
            .send()
            .await?;
        let status = answer.status();
        let body = answer.text().await?;
        assert!(
            status == StatusCode::CONFLICT && body.contains("being deleted"),
            "{action} was answered {status} {body}"
        );
    }
    Ok(())
}

/// A persistent runner registers itself, so a deletion may come too early to find
/// its registration (#412). The reconciler looks again once the machine has
/// removed the container; a pool deleted before that takes the runner's row with
/// it, so the deletion leaves the look to be done. Not for a runner whose
/// registration was found, nor for one already looked after.
#[tokio::test]
async fn deleting_a_pool_keeps_the_last_look_for_a_registration() -> Result<()> {
    type Look = (String, String, String, Option<String>, Option<i64>);
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, false).await?;
    for (runner, github, ephemeral, settled) in [
        ("late", None, false, false),
        ("found", Some(7_i64), false, false),
        ("ephemeral", None, true, false),
        ("settled", None, false, true),
    ] {
        for statement in [
            "INSERT INTO runners (id,pool_id,name,status,deleted_at,github_runner_id,ephemeral,created_at,updated_at)
               VALUES (?1,?2,?1 || '-name','deleted',2,?3,?4,1,2)",
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES (?1 || '-op','submit_workload','reconciler',?2,?1,'hash','succeeded',1,1)",
            "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               SELECT ?1 || '-op',?1,1,'ci_runner',?2,profile_id,target_id,1,'admitted',1,1 FROM profile_ci_targets WHERE profile_id=?2 || '-profile'",
            "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at,local_absence_proven_at,delayed_starts_excluded_at)
               SELECT ?1 || '-placement',?1 || '-op',?1,1,host_id,backend_id,host_epoch,1,target_id,'{}',1000,1024,0,'cleaned',1,2,2,2
                 FROM workload_placements WHERE id=?2 || '-placement-1'",
        ] {
            sqlx::query(statement)
                .bind(runner)
                .bind(POOL)
                .bind(github)
                .bind(ephemeral)
                .execute(&f.database)
                .await?;
        }
        if settled {
            sqlx::query("DELETE FROM placement_finish_queue WHERE placement_id=?1 || '-placement'")
                .bind(runner)
                .execute(&f.database)
                .await?;
        }
    }
    assert_eq!(delete(&f).send().await?.status(), StatusCode::OK);
    assert!(!pool_exists(&f).await?);
    let looks: Vec<Look> = sqlx::query_as(
        "SELECT id,runner_name,target_owner,target_repository,github_runner_id FROM github_runner_cleanup",
    )
    .fetch_all(&f.database)
    .await?;
    assert_eq!(
        looks,
        [(
            "late".to_owned(),
            "late-name".to_owned(),
            "fixture".to_owned(),
            None,
            None
        )]
    );
    Ok(())
}

/// A runner the API deletes while it waits for a machine takes its start request
/// with it, whether an operator deletes it or pauses its pool (#295). The
/// request of another runner stays.
#[tokio::test]
async fn deleting_a_waiting_runner_or_pausing_its_pool_cancels_its_start_request() -> Result<()> {
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, false).await?;
    for runner in ["waits-1", "waits-2"] {
        for statement in [
            "INSERT INTO runners (id,pool_id,name,status,created_at,updated_at) VALUES (?1,?2,?1,'starting',1,1)",
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,created_at,updated_at)
               VALUES (?1 || '-op','submit_workload','reconciler',?2,?1,'hash',1,1)",
            "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,created_at,updated_at)
               SELECT ?1 || '-op',?1,1,'ci_runner',?2,profile_id,target_id,1,1,1 FROM profile_ci_targets WHERE profile_id=?2 || '-profile'",
        ] {
            sqlx::query(statement)
                .bind(runner)
                .bind(POOL)
                .execute(&f.database)
                .await?;
        }
    }
    let gone = ("deleted", "cancelled", "cancelled");
    for (path, action, expected) in [
        (
            "runners/waits-1".to_owned(),
            "delete",
            [gone, ("starting", "queued", "queued")],
        ),
        (format!("runner-pools/{POOL}"), "pause", [gone, gone]),
    ] {
        let answer = f
            .client
            .post(format!("{}/api/v1/{path}/action", f.origin))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({"action": action}))
            .send()
            .await?;
        assert_eq!(answer.status(), StatusCode::OK, "{action}");
        let states: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT r.status,i.status,o.status FROM workload_intents i
               JOIN fleet_operations o ON o.id=i.id JOIN runners r ON r.id=i.workload_id
              WHERE r.id LIKE 'waits-%' ORDER BY r.id",
        )
        .fetch_all(&f.database)
        .await?;
        let states = states
            .iter()
            .map(|(runner, request, operation)| (&**runner, &**request, &**operation))
            .collect::<Vec<_>>();
        assert_eq!(
            states, expected,
            "{action}: each runner, its request and its operation"
        );
    }
    Ok(())
}

/// Neither fleet save changes a pool that is being deleted: its platforms and
/// its runner counts are what would put it back to work.
#[tokio::test]
async fn a_pool_being_deleted_refuses_new_fleet_settings() -> Result<()> {
    let f = Fixture::new().await?;
    seed_administered_pool(&f, SMALL, true).await?;
    let saved = "SELECT min_count,desired_count,max_count,
                        (SELECT group_concat(id || ':' || revision || ':' || (archived_at IS NULL))
                           FROM pool_execution_profiles WHERE pool_id=runner_pools.id)
                   FROM runner_pools WHERE id=?";
    let before: (i64, i64, i64, String) = sqlx::query_as(saved)
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
    let profile = |memory_mib: u32, in_memory_tmp: Option<bool>| {
        let mut body = json!({
            "enabled": true, "placement": "machines", "mode": "ephemeral",
            "cpuMillis": 2000, "memoryMib": memory_mib, "diskBytes": 0,
            "platforms": [{"runtimeKind": "docker", "executionOs": "linux",
                           "architecture": "x64", "image": "runner:other"}],
        });
        if let Some(in_memory_tmp) = in_memory_tmp {
            body["inMemoryTmp"] = json!(in_memory_tmp);
        }
        body
    };
    // With `inMemoryTmp` (#394) too, and also when the memory has no room for
    // it: the pool being deleted is the answer, before the setting is judged.
    let saves = [
        ("profile", "profile", profile(2048, None)),
        (
            "profile with inMemoryTmp",
            "profile",
            profile(2048, Some(true)),
        ),
        (
            "profile with no room for inMemoryTmp",
            "profile",
            profile(1024, Some(true)),
        ),
        (
            "capacity",
            "capacity",
            json!({"minCount": 1, "desiredCount": 2, "maxCount": 3}),
        ),
    ];
    for (what, path, body) in saves {
        let answer = f
            .client
            .put(f.url(&format!("/pools/{POOL}/{path}")))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&body)
            .send()
            .await?;
        let status = answer.status();
        let answer = answer.json::<Value>().await?;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::CONFLICT, &json!("revision_conflict")),
            "the {what} save was answered {answer}"
        );
    }
    let after: (i64, i64, i64, String) = sqlx::query_as(saved)
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
    assert_eq!(after, before);
    Ok(())
}

/// The API's own runner start reads the pool, asks the manager for capacity
/// and only then records the runner. A delete request can land in between:
/// no runner is recorded or started, and the capacity is given back.
#[tokio::test]
async fn a_start_whose_pool_is_marked_for_deletion_meanwhile_records_no_runner() -> Result<()> {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let database = Arc::new(OnceLock::<SqlitePool>::new());
    let (seen, marking) = (Arc::clone(&calls), Arc::clone(&database));
    // A manager that marks the pool as its delete request would, while the
    // API waits for the admission.
    let manager =
        axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
            let (seen, marking) = (Arc::clone(&seen), Arc::clone(&marking));
            async move {
                let call = format!("{method} {}", uri.path());
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(call.clone());
                let answer = match call.as_str() {
                    "GET /v1/runners" => json!({"runners": []}),
                    "POST /v1/admissions" => {
                        if let Some(database) = marking.get() {
                            let marked = sqlx::query(
                                "UPDATE runner_pools SET paused=1,state='deleting' WHERE id=?",
                            )
                            .bind(POOL)
                            .execute(database)
                            .await;
                            assert!(marked.is_ok(), "the pool was not marked: {marked:?}");
                        }
                        json!({"leaseId": "lease-1"})
                    }
                    _ => json!({}),
                };
                axum::Json(answer)
            }
        });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, manager).await });

    let f = Fixture::with_manager(&url).await?;
    seed_administered_pool(&f, SMALL, false).await?;
    enable_builtin_host(&f).await?;
    sqlx::query("UPDATE runner_pools SET desired_count=1,max_count=2 WHERE id=?")
        .bind(POOL)
        .execute(&f.database)
        .await?;
    assert!(database.set(f.database.clone()).is_ok());

    let answer = f
        .client
        .post(format!("{}/api/v1/runner-pools/{POOL}/action", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(&json!({"action": "reconcile"}))
        .send()
        .await?;
    let status = answer.status();
    let body = answer.text().await?;
    assert!(
        status == StatusCode::CONFLICT && body.contains("being deleted"),
        "the reconcile was answered {status} {body}"
    );
    let recorded: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runners WHERE pool_id=? AND deleted_at IS NULL")
            .bind(POOL)
            .fetch_one(&f.database)
            .await?;
    assert_eq!(recorded, 0, "a runner was recorded");
    let calls = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(
        calls
            .iter()
            .any(|call| call == "DELETE /v1/admissions/lease-1")
            && !calls.iter().any(|call| call == "POST /v1/runners"),
        "the manager was asked {calls:?}"
    );
    Ok(())
}
