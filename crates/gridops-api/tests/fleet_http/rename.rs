//! #459: an operator renames a machine through the real API binary.
//! `PUT /api/v1/fleet/hosts/{host_id}/name` takes `name` and
//! `expectedRevision` and answers the stored name with the new revision. Only
//! the shown name changes, and nothing the agent sends brings the old one back.
//!
//! Who may call it is also in `token_access::rename_route_negative_matrix`.

use std::sync::Arc;

use super::{
    api_tokens::{member_cookie, member_fixture},
    placement::{
        FakeDocker, active_machine, eventually, issue_start, placement_state, prepared_placement,
        run, seed_pool, supervisor,
    },
    *,
};

const RENAMED: &str = "fleet.host.renamed";

async fn rename(f: &Fixture, host: &str, revision: i64, name: &str) -> Result<Response> {
    Ok(f.client
        .put(f.url(&format!("/hosts/{host}/name")))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(&json!({"name": name, "expectedRevision": revision}))
        .send()
        .await?)
}

async fn get(f: &Fixture, path: &str) -> Result<Value> {
    Ok(f.client
        .get(f.url(path))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

async fn shown_name(f: &Fixture, host: &str) -> Result<Value> {
    Ok(get(f, &format!("/hosts/{host}")).await?["item"]["name"].clone())
}

/// The stored name and revision.
async fn stored(f: &Fixture, host: &str) -> Result<(String, i64)> {
    Ok(
        sqlx::query_as("SELECT name,revision FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?,
    )
}

/// Everything about the machine a rename must leave alone.
async fn rest(f: &Fixture, host: &str) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT json_array(h.id,h.host_os,h.architecture,h.enrollment_state,h.lifecycle_state,
                h.integrity_state,h.epoch,h.boot_id,h.agent_session_id,h.hardware_fingerprint,
                h.tags_json,h.current_enrollment_id,h.current_credential_generation,h.retired_at,
                (SELECT json_group_array(json_array(d.id,d.cpu_millis,d.memory_mib,d.disk_bytes,d.revision))
                   FROM host_resource_domains d WHERE d.host_id=h.id),
                (SELECT json_group_array(json_array(b.id,b.enabled)) FROM host_backends b WHERE b.host_id=h.id),
                (SELECT COUNT(*) FROM host_target_grants g WHERE g.host_id=h.id AND g.revoked_at IS NULL),
                (SELECT COUNT(*) FROM host_credentials c WHERE c.host_id=h.id AND c.revoked_at IS NULL))
           FROM fleet_hosts h WHERE h.id=?",
    )
    .bind(host)
    .fetch_one(&f.database)
    .await?)
}

/// How many renames were recorded, as events and as audit entries.
async fn records(f: &Fixture) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM fleet_events WHERE kind=?1),
                (SELECT COUNT(*) FROM audit_events WHERE action=?1)",
    )
    .bind(RENAMED)
    .fetch_one(&f.database)
    .await?)
}

/// A machine that enrolled, called `name`, in `lifecycle`. No agent runs.
async fn machine(f: &Fixture, name: &str, lifecycle: &str) -> Result<String> {
    let issued = f.issue(&format!("rename-{}", Uuid::new_v4())).await?;
    let response = f.consume(issued["code"].as_str().context("code")?).await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: Value = response.json().await?;
    let host = body["host_id"].as_str().context("host ID")?.to_owned();
    sqlx::query(
        "UPDATE fleet_hosts SET name=?,enrollment_state='approved',lifecycle_state=? WHERE id=?",
    )
    .bind(name)
    .bind(lifecycle)
    .bind(&host)
    .execute(&f.database)
    .await?;
    Ok(host)
}

async fn refused(response: Response, says: &str) -> Result<()> {
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{says}");
    let body: Value = response.json().await?;
    assert_eq!(body["code"], "invalid_request", "{body}");
    let message = body["message"].as_str().context("message")?;
    assert!(message.contains(says), "{message:?} does not say {says:?}");
    Ok(())
}

#[tokio::test]
async fn a_renamed_machine_reads_back_trimmed_and_the_event_has_both_names() -> Result<()> {
    let f = Fixture::new().await?;
    let host = machine(&f, "rented-1", "active").await?;
    let before = rest(&f, &host).await?;
    let (_, revision) = stored(&f, &host).await?;

    let response = rename(&f, &host, revision, "  Comet \n").await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    assert_eq!(body, json!({"name": "Comet", "revision": revision + 1}));
    assert_eq!(stored(&f, &host).await?, ("Comet".to_owned(), revision + 1));
    assert_eq!(rest(&f, &host).await?, before, "more than the name changed");

    // The machine's page and the list show it, with the revision for a next change.
    let read = get(&f, &format!("/hosts/{host}")).await?;
    assert_eq!(read["item"]["name"], "Comet");
    assert_eq!(read["item"]["policyRevision"], revision + 1);
    let list = get(&f, "/hosts?limit=100").await?;
    assert!(
        list["items"]
            .as_array()
            .context("items")?
            .iter()
            .any(|item| item["id"] == host.as_str() && item["name"] == "Comet"),
        "{list}"
    );

    // One event and one audit entry, naming who, the old and the new name.
    for sql in [
        "SELECT actor_user_id,detail_json FROM fleet_events WHERE kind=? AND host_id=?",
        "SELECT actor_user_id,metadata FROM audit_events WHERE action=? AND target_id=?",
    ] {
        let rows: Vec<(Option<String>, String)> = sqlx::query_as(sql)
            .bind(RENAMED)
            .bind(&host)
            .fetch_all(&f.database)
            .await?;
        assert_eq!(rows.len(), 1, "{sql}");
        assert_eq!(rows[0].0.as_deref(), Some("fleet-user"));
        assert_eq!(
            serde_json::from_str::<Value>(&rows[0].1)?,
            json!({"from": "rented-1", "to": "Comet"})
        );
    }
    let events = get(&f, &format!("/hosts/{host}/events?limit=100")).await?;
    let renames = events["items"]
        .as_array()
        .context("events")?
        .iter()
        .filter(|event| event["kind"] == "host_renamed")
        .count();
    assert_eq!(renames, 1, "{events}");

    // The same name again changes and records nothing.
    let again = rename(&f, &host, revision + 1, "Comet").await?;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(
        again.json::<Value>().await?,
        json!({"name": "Comet", "revision": revision + 1})
    );
    assert_eq!(records(&f).await?, (1, 1));
    // A change of case only is a rename, not a clash with itself.
    let cased = rename(&f, &host, revision + 1, "COMET").await?;
    assert_eq!(cased.status(), StatusCode::OK);
    assert_eq!(shown_name(&f, &host).await?, "COMET");
    Ok(())
}

#[tokio::test]
async fn an_empty_long_unprintable_or_taken_name_is_refused_and_changes_nothing() -> Result<()> {
    let f = Fixture::new().await?;
    let host = machine(&f, "rented-1", "active").await?;
    machine(&f, "Bärli", "draining").await?;
    let retired = machine(&f, "Halley", "retired").await?;
    let before = stored(&f, &host).await?;
    let revision = before.1;

    for name in ["", "   ", "\t\n"] {
        refused(rename(&f, &host, revision, name).await?, "1 to 128").await?;
    }
    refused(
        rename(&f, &host, revision, &"x".repeat(129)).await?,
        "1 to 128",
    )
    .await?;
    for name in [
        "Com\net",
        "Com\u{0}et",
        "Com\u{7f}et",
        "\u{200b}",
        "Bärli\u{200b}",
        "\u{202e}temoC",
    ] {
        refused(rename(&f, &host, revision, name).await?, "control").await?;
    }
    // Taken, whatever the case, beyond ASCII too.
    for name in ["Bärli", "BÄRLI", " bärli "] {
        refused(rename(&f, &host, revision, name).await?, "already").await?;
    }
    assert_eq!(stored(&f, &host).await?, before);
    assert_eq!(records(&f).await?, (0, 0));

    // A retired machine's name is free, and 128 characters are allowed,
    // counted as characters.
    let reused = rename(&f, &host, revision, "halley").await?;
    assert_eq!(reused.status(), StatusCode::OK);
    let longest = "ä".repeat(128);
    let long = rename(&f, &host, revision + 1, &longest).await?;
    assert_eq!(long.status(), StatusCode::OK);
    assert_eq!(shown_name(&f, &host).await?, longest);

    // A retired machine can be renamed; it never returns, so it can't clash.
    let (_, revision) = stored(&f, &retired).await?;
    let old = rename(&f, &retired, revision, "Bärli").await?;
    assert_eq!(old.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_machine_is_renamed_in_every_lifecycle_but_not_once_deleted() -> Result<()> {
    let f = Fixture::new().await?;
    for lifecycle in ["active", "paused", "draining", "maintenance", "retired"] {
        let host = machine(&f, &format!("old-{lifecycle}"), lifecycle).await?;
        let before = rest(&f, &host).await?;
        let (_, revision) = stored(&f, &host).await?;
        let response = rename(&f, &host, revision, &format!("new-{lifecycle}")).await?;
        assert_eq!(response.status(), StatusCode::OK, "{lifecycle}");
        assert_eq!(shown_name(&f, &host).await?, format!("new-{lifecycle}"));
        assert_eq!(rest(&f, &host).await?, before, "{lifecycle}");
    }

    let gone = machine(&f, "gone", "retired").await?;
    sqlx::query("UPDATE host_credentials SET revoked_at=1 WHERE host_id=?")
        .bind(&gone)
        .execute(&f.database)
        .await?;
    sqlx::query("UPDATE fleet_hosts SET enrollment_state='revoked',deleted_at=1 WHERE id=?")
        .bind(&gone)
        .execute(&f.database)
        .await?;
    let (_, revision) = stored(&f, &gone).await?;
    error(
        rename(&f, &gone, revision, "back").await?,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_stale_revision_and_a_user_who_may_only_read_are_refused() -> Result<()> {
    let f = member_fixture().await?;
    let host = machine(&f, "rented-1", "active").await?;
    let before = stored(&f, &host).await?;
    for stale in [before.1 + 1, before.1 + 5] {
        error(
            rename(&f, &host, stale, "Comet").await?,
            StatusCode::CONFLICT,
            "revision_conflict",
        )
        .await?;
    }
    sqlx::query("INSERT INTO host_user_grants (host_id,user_id,permission) VALUES (?,'fleet-member','read')")
        .bind(&host)
        .execute(&f.database)
        .await?;
    let refused = f
        .client
        .put(f.url(&format!("/hosts/{host}/name")))
        .header(header::COOKIE, member_cookie(&f).await?)
        .header(header::ORIGIN, &f.origin)
        .json(&json!({"name": "Comet", "expectedRevision": before.1}))
        .send()
        .await?;
    error(refused, StatusCode::FORBIDDEN, "forbidden").await?;
    assert_eq!(stored(&f, &host).await?, before);
    assert_eq!(records(&f).await?, (0, 0));

    // Two operators with the same read: the second is told, not overwritten.
    assert_eq!(
        rename(&f, &host, before.1, "Comet").await?.status(),
        StatusCode::OK
    );
    error(
        rename(&f, &host, before.1, "Halley").await?,
        StatusCode::CONFLICT,
        "revision_conflict",
    )
    .await?;
    assert_eq!(shown_name(&f, &host).await?, "Comet");
    Ok(())
}

/// `enroll --replace` sends the enrollment name again with a recovery code:
/// the machine gets its new credential and keeps its new name. A code issued
/// before the rename is refused.
#[tokio::test]
async fn a_recovery_keeps_the_new_name_and_an_older_code_stops_working() -> Result<()> {
    let f = Fixture::new().await?;
    let host = machine(&f, "rented-1", "active").await?;
    let recover = |key: &'static str, revision: i64| {
        f.admin_post(&format!("/hosts/{host}/recover"))
            .header("idempotency-key", key)
            .json(&json!({"expectedRevision": revision}))
            .send()
    };
    let (_, revision) = stored(&f, &host).await?;
    let early: Value = recover("before-the-rename", revision).await?.json().await?;
    let (_, revision) = stored(&f, &host).await?;
    let renamed = rename(&f, &host, revision, "Comet").await?;
    assert_eq!(renamed.status(), StatusCode::OK);
    let refused = f
        .consume(early["code"].as_str().context("early code")?)
        .await?;
    assert!(refused.status().is_client_error(), "{}", refused.status());

    let (_, revision) = stored(&f, &host).await?;
    let issued = recover("after-the-rename", revision).await?;
    assert_eq!(issued.status(), StatusCode::CREATED);
    let issued: Value = issued.json().await?;
    let recovered = f.consume(issued["code"].as_str().context("code")?).await?;
    assert_eq!(recovered.status(), StatusCode::CREATED);
    assert_eq!(recovered.json::<Value>().await?["host_id"], host.as_str());
    assert_eq!(shown_name(&f, &host).await?, "Comet");
    Ok(())
}

/// The agent keeps its session, its runner goes on, and an agent that starts
/// again under its enrollment name (`fleet-host`) and reports its inventory
/// leaves the new name in place.
#[tokio::test]
async fn a_rename_leaves_the_running_job_alone_and_survives_the_agents_restart() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement = prepared_placement(&f, &machine, workload).await?;
    issue_start(&f, placement, workload, 55_000).await?;
    eventually("running runner", || async {
        Ok((placement_state(&f, placement).await? == "running").then_some(()))
    })
    .await?;
    let session = || async {
        anyhow::Ok(
            sqlx::query_as::<_, (Option<String>, Option<i64>, Option<i64>)>(
                "SELECT agent_session_id,last_heartbeat_at,last_inventory_at FROM fleet_hosts WHERE id=?",
            )
            .bind(&host)
            .fetch_one(&f.database)
            .await?,
        )
    };
    let commands = || async {
        anyhow::Ok(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM host_commands WHERE host_id=?")
                .bind(&host)
                .fetch_one(&f.database)
                .await?,
        )
    };

    let before = rest(&f, &host).await?;
    let sent = commands().await?;
    let (old, revision) = stored(&f, &host).await?;
    assert_eq!(old, "fleet-host");
    let response = rename(&f, &host, revision, "Comet").await?;
    assert_eq!(response.status(), StatusCode::OK);

    // Heartbeats go on in the same session, with the runner still running.
    let (_, renamed_at, _) = session().await?;
    eventually("a later heartbeat", || async {
        Ok((session().await?.1 > renamed_at).then_some(()))
    })
    .await?;
    assert_eq!(rest(&f, &host).await?, before);
    assert_eq!(placement_state(&f, placement).await?, "running");
    assert_eq!(
        commands().await?,
        sent,
        "the rename sent the agent a command"
    );

    // The agent restarts: a new session with a fresh inventory.
    let (old_session, _, old_inventory) = session().await?;
    let super::placement::Machine {
        journal,
        stop,
        running,
        ..
    } = machine;
    let _ = stop.send(());
    running.await??;
    let (stop, running) = run(supervisor(&f.origin, journal, runtime)?);
    eventually("the restarted agent's inventory", || async {
        let (session, _, inventory) = session().await?;
        Ok(
            (session.is_some() && session != old_session && inventory > old_inventory)
                .then_some(()),
        )
    })
    .await?;
    assert_eq!(shown_name(&f, &host).await?, "Comet");
    assert_eq!(placement_state(&f, placement).await?, "running");
    let _ = stop.send(());
    running.await??;
    Ok(())
}
