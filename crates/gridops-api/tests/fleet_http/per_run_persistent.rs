//! A pool can't get the per-run setting (`perRunRunners`) together with a
//! persistent mode, whichever way it is saved (#420): created, edited, or given
//! machine platforms, which have a mode of their own. A pool that already has
//! the combination keeps working, and can be edited out of it.

use super::{
    placement::seed_pool,
    pool_choice::{audited, create, edit_of, put, read},
    tart_outage::send,
    *,
};

/// What every refusal says. The web app shows a fleet message only when it has
/// at most 128 characters.
const REFUSED: &str = "Per-run runners must be ephemeral: set the pool's mode and its platforms' to \
     ephemeral, or turn `perRunRunners` off.";

/// A Docker pool: the Tart provider is ephemeral by a rule of its own.
fn docker(delta: &Value) -> Result<Value> {
    let mut body = json!({
        "provider": "docker", "providers": ["docker"],
        "image": "runner:fixture", "dockerImage": "runner:fixture", "tartImage": "",
    });
    for (key, value) in delta.as_object().context("delta")? {
        body[key] = value.clone();
    }
    Ok(body)
}

/// Fleet settings with one Linux platform. Without `id` the platform is new
/// and replaces the pool's others.
fn platforms(mode: &str, enabled: bool, id: Option<&Value>) -> Value {
    let mut platform = json!({"runtimeKind": "docker", "executionOs": "linux",
                              "architecture": "x64", "image": "runner:fixture"});
    if let Some(id) = id {
        platform["id"] = id.clone();
    }
    json!({"enabled": enabled, "mode": mode, "cpuMillis": 1000, "memoryMib": 2048,
           "diskBytes": 0, "platforms": [platform]})
}

async fn save_platforms(f: &Fixture, id: &str, body: &Value) -> Result<(StatusCode, Value)> {
    let path = format!("/api/v1/fleet/pools/{id}/profile");
    let (status, answer) = send(f, reqwest::Method::PUT, &path, Some(body.clone())).await?;
    Ok((status, serde_json::from_str(&answer)?))
}

/// Everything a save could have changed, and how many saves were audited.
async fn stored(f: &Fixture, id: &str) -> Result<(String, i64)> {
    let pool: String = sqlx::query_scalar(
        "SELECT json_object('mode',mode,'ephemeral',ephemeral,'perRun',per_run_runners,
                  'name',name,'max',max_count,'version',configuration_version,
                  'updated',updated_at,'platforms',
                  (SELECT json_group_array(json_array(id,revision,enabled,mode,archived_at))
                     FROM pool_execution_profiles WHERE pool_id=runner_pools.id))
           FROM runner_pools WHERE id=?",
    )
    .bind(id)
    .fetch_one(&f.database)
    .await?;
    let saves = audited(f, id, "runner_pool.updated").await?.len()
        + audited(f, id, "fleet.pool.profile_saved").await?.len();
    Ok((pool, i64::try_from(saves)?))
}

/// The edit is refused with the text, and stores nothing.
async fn edit_is_refused(f: &Fixture, id: &str, delta: &Value) -> Result<()> {
    let before = stored(f, id).await?;
    let body = edit_of(&read(f, id).await?, delta)?;
    let (status, answer) = put(f, id, &body).await?;
    assert_eq!(
        (status, &answer["error"]),
        (StatusCode::BAD_REQUEST, &json!(REFUSED)),
        "{delta}: {answer}"
    );
    assert_eq!(stored(f, id).await?, before, "{delta}");
    Ok(())
}

async fn edit(f: &Fixture, id: &str, delta: &Value) -> Result<()> {
    let body = edit_of(&read(f, id).await?, delta)?;
    let (status, answer) = put(f, id, &body).await?;
    assert_eq!(status, StatusCode::OK, "{delta}: {answer}");
    Ok(())
}

/// The fleet save is refused with the text in the fleet error's own contract,
/// which the web app parses, and changes neither the pool nor its platforms.
async fn platforms_are_refused(f: &Fixture, id: &str, body: &Value) -> Result<()> {
    let before = stored(f, id).await?;
    let (status, answer) = save_platforms(f, id, body).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "invalid_request", "{answer}");
    assert_eq!(answer["message"], REFUSED, "{answer}");
    let _: FleetErrorResponse = serde_json::from_value(answer)?;
    assert_eq!(stored(f, id).await?, before);
    Ok(())
}

async fn platforms_are_saved(f: &Fixture, id: &str, body: &Value) -> Result<Value> {
    let (status, answer) = save_platforms(f, id, body).await?;
    assert_eq!(status, StatusCode::OK, "{body}: {answer}");
    Ok(answer["item"]["platforms"][0]["id"].clone())
}

#[tokio::test]
async fn a_new_pool_with_the_per_run_setting_and_a_persistent_mode_is_refused() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let mut body = json!({
        "installationId": 1, "name": "both", "scope": "organization", "labels": [],
        "desiredCount": 0, "minCount": 0, "maxCount": 2, "autoscalingEnabled": false,
        "queueScaleFactor": 1, "idleTimeoutMinutes": 5, "cpuLimit": 4, "memoryLimitMb": 8192,
        "runnerGroupId": 1,
    });
    for (key, value) in docker(&json!({"mode": "persistent", "perRunRunners": true}))?
        .as_object()
        .context("body")?
    {
        body[key] = value.clone();
    }
    let path = "/api/v1/runner-pools";
    let (status, answer) = send(&f, reqwest::Method::POST, path, Some(body)).await?;
    let answer: Value = serde_json::from_str(&answer)?;
    assert_eq!(
        (status, &answer["error"]),
        (StatusCode::BAD_REQUEST, &json!(REFUSED)),
        "{answer}"
    );
    let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runner_pools WHERE name='both'")
        .fetch_one(&f.database)
        .await?;
    assert_eq!(made, 0);

    // Either one alone is a pool as before.
    create(&f, "kept", &docker(&json!({"mode": "persistent"}))?).await?;
    create(&f, "per-run", &docker(&json!({"perRunRunners": true}))?).await?;
    Ok(())
}

#[tokio::test]
async fn an_edit_that_gives_a_pool_both_is_refused() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let persistent = create(&f, "kept", &docker(&json!({"mode": "persistent"}))?).await?;
    edit_is_refused(&f, &persistent, &json!({"perRunRunners": true})).await?;

    // The body leaves the setting out: the stored one counts.
    let per_run = create(&f, "per-run", &docker(&json!({"perRunRunners": true}))?).await?;
    edit_is_refused(&f, &per_run, &json!({"mode": "persistent"})).await?;

    let plain = create(&f, "plain", &docker(&json!({}))?).await?;
    let both = json!({"mode": "persistent", "perRunRunners": true});
    edit_is_refused(&f, &plain, &both).await?;

    // Changing one for the other is no combination.
    let swap = json!({"mode": "ephemeral", "perRunRunners": true});
    edit(&f, &persistent, &swap).await?;
    let swap = json!({"mode": "persistent", "perRunRunners": false});
    edit(&f, &per_run, &swap).await?;
    Ok(())
}

/// The pool's own mode is ephemeral, but its machine platforms are not.
#[tokio::test]
async fn the_setting_is_refused_on_a_pool_whose_platforms_are_persistent() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    // Only with the built-in host on may a pool's platforms be off.
    sqlx::query("INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1)")
        .execute(&f.database)
        .await?;
    let on = json!({"perRunRunners": true});
    let id = create(&f, "machines", &docker(&json!({}))?).await?;
    let platform = platforms_are_saved(&f, &id, &platforms("persistent", true, None)).await?;
    edit_is_refused(&f, &id, &on).await?;

    // Platforms that are off start no runner. Switching them on is then what
    // makes the combination.
    let off = platforms("persistent", false, Some(&platform));
    platforms_are_saved(&f, &id, &off).await?;
    edit(&f, &id, &on).await?;
    platforms_are_refused(&f, &id, &platforms("persistent", true, Some(&platform))).await?;

    // A persistent platform that a save replaced no longer counts.
    let other = create(&f, "replaced", &docker(&json!({}))?).await?;
    platforms_are_saved(&f, &other, &platforms("persistent", true, None)).await?;
    platforms_are_saved(&f, &other, &platforms("ephemeral", true, None)).await?;
    edit(&f, &other, &on).await?;
    Ok(())
}

#[tokio::test]
async fn persistent_platforms_are_refused_on_a_pool_with_the_per_run_setting() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let id = create(&f, "per-run", &docker(&json!({"perRunRunners": true}))?).await?;
    platforms_are_refused(&f, &id, &platforms("persistent", true, None)).await?;

    let platform = platforms_are_saved(&f, &id, &platforms("ephemeral", true, None)).await?;
    let persistent = platforms("persistent", true, Some(&platform));
    platforms_are_refused(&f, &id, &persistent).await?;

    // With the setting off the same save goes through.
    edit(&f, &id, &json!({"perRunRunners": false})).await?;
    platforms_are_saved(&f, &id, &persistent).await?;
    Ok(())
}

/// Pools that got the combination before it was refused: one by its own mode,
/// one by its platforms.
#[tokio::test]
async fn a_pool_that_already_has_both_keeps_working_and_can_leave_it() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    for by_platform in [false, true] {
        let mode = if by_platform {
            "ephemeral"
        } else {
            "persistent"
        };
        let name = if by_platform {
            "by-platform"
        } else {
            "by-mode"
        };
        let id = create(&f, name, &docker(&json!({"mode": mode}))?).await?;
        let platform = platforms_are_saved(&f, &id, &platforms("persistent", true, None)).await?;
        if !by_platform {
            let ephemeral = platforms("ephemeral", true, Some(&platform));
            platforms_are_saved(&f, &id, &ephemeral).await?;
        }
        let combined = async || {
            sqlx::query("UPDATE runner_pools SET per_run_runners=1 WHERE id=?")
                .bind(&id)
                .execute(&f.database)
                .await
        };
        combined().await?;

        let renamed = format!("{name}-renamed");
        for delta in [
            json!({}),
            json!({"perRunRunners": true}),
            json!({"maxCount": 3}),
            json!({"name": renamed}),
        ] {
            edit(&f, &id, &delta).await?;
        }
        let detail = read(&f, &id).await?;
        assert_eq!(
            [
                &detail["mode"],
                &detail["perRunRunners"],
                &detail["maxCount"],
                &detail["name"]
            ],
            [&json!(mode), &json!(true), &json!(3), &json!(renamed)]
        );
        let as_stored = if by_platform {
            "persistent"
        } else {
            "ephemeral"
        };
        let same = platforms(as_stored, true, Some(&platform));
        platforms_are_saved(&f, &id, &same).await?;

        // Out of it by the setting, and not back.
        edit(&f, &id, &json!({"perRunRunners": false})).await?;
        edit_is_refused(&f, &id, &json!({"perRunRunners": true})).await?;

        // Out of it by the mode, and not back.
        combined().await?;
        if by_platform {
            let ephemeral = platforms("ephemeral", true, Some(&platform));
            platforms_are_saved(&f, &id, &ephemeral).await?;
            platforms_are_refused(&f, &id, &same).await?;
        } else {
            edit(&f, &id, &json!({"mode": "ephemeral"})).await?;
            edit_is_refused(&f, &id, &json!({"mode": "persistent"})).await?;
        }
    }
    Ok(())
}

/// Many pools at once, each edited to have the setting while a fleet save makes
/// its platforms persistent. Whichever comes first, no pool gets both. The
/// saves wait for one another, so a check made before a save has the database
/// to itself goes wrong here within a few rounds.
#[tokio::test]
async fn an_edit_and_a_fleet_save_at_once_never_add_up_to_both() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let mut pools = Vec::new();
    for number in 0..12 {
        let id = create(&f, &format!("raced-{number}"), &docker(&json!({}))?).await?;
        let platform = platforms_are_saved(&f, &id, &platforms("ephemeral", true, None)).await?;
        let on = edit_of(&read(&f, &id).await?, &json!({"perRunRunners": true}))?;
        pools.push((id, on, platforms("persistent", true, Some(&platform))));
    }
    for round in 0..8 {
        let answers =
            futures_util::future::join_all(pools.iter().map(async |(id, on, persistent)| {
                let (edited, saved) =
                    tokio::join!(put(&f, id, on), save_platforms(&f, id, persistent));
                anyhow::Ok((edited?.0, saved?.0))
            }))
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let both: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM runner_pools pool WHERE per_run_runners=1 AND EXISTS (
               SELECT 1 FROM pool_execution_profiles WHERE pool_id=pool.id AND mode='persistent')",
        )
        .fetch_all(&f.database)
        .await?;
        assert!(both.is_empty(), "round {round}: {both:?}, {answers:?}");
        assert!(
            answers
                .iter()
                .any(|(edited, saved)| [edited, saved].contains(&&StatusCode::OK)),
            "round {round}: {answers:?}"
        );
        sqlx::raw_sql(
            "UPDATE runner_pools SET per_run_runners=0;
             UPDATE pool_execution_profiles SET mode='ephemeral';",
        )
        .execute(&f.database)
        .await?;
    }
    Ok(())
}

/// The setting comes on after a fleet save has begun. The save writes the CI
/// targets before its own transaction, so a trigger there stands in for the
/// other save.
#[tokio::test]
async fn a_fleet_save_judges_the_setting_stored_since_it_began() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let id = create(&f, "given-platforms", &docker(&json!({}))?).await?;
    let platform = platforms_are_saved(&f, &id, &platforms("ephemeral", true, None)).await?;
    sqlx::raw_sql(
        "CREATE TRIGGER another_save BEFORE INSERT ON fleet_ci_targets
         BEGIN UPDATE runner_pools SET per_run_runners=1 WHERE name='given-platforms'; END;",
    )
    .execute(&f.database)
    .await?;
    let persistent = platforms("persistent", true, Some(&platform));
    let (status, answer) = save_platforms(&f, &id, &persistent).await?;
    assert_eq!(
        (status, &answer["message"]),
        (StatusCode::BAD_REQUEST, &json!(REFUSED)),
        "{answer}"
    );
    // The trigger did its part: the save began with the setting off.
    let detail = read(&f, &id).await?;
    assert_eq!(detail["perRunRunners"], true);
    let modes: Vec<String> =
        sqlx::query_scalar("SELECT mode FROM pool_execution_profiles WHERE pool_id=?")
            .bind(&id)
            .fetch_all(&f.database)
            .await?;
    assert_eq!(modes, ["ephemeral"]);
    Ok(())
}
