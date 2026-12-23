//! The pool setting for per-run runners (#409), `perRunRunners`, through the
//! existing pool API, and the runner the API starts itself, which stays a
//! plain one: it never takes part in a run's count.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    routing::{get, post},
};

use super::{
    placement::seed_pool,
    pool_choice::{audited, create, edit_of, put, read},
    tart_outage::{app_private_key, send},
    *,
};

const LABEL: &str = "self-hosted-linux-fast";

/// `POST`, `PUT` and both `GET`s carry the setting: off unless set, kept by an
/// edit that leaves it out, audited, and changed without replacing the pool's
/// runners.
#[tokio::test]
async fn the_per_run_setting_is_off_by_default_kept_by_edits_and_audited() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let plain = create(&f, "plain", &json!({})).await?;
    assert_eq!(read(&f, &plain).await?["perRunRunners"], false);
    let id = create(&f, "per-run", &json!({"perRunRunners": true})).await?;
    let detail = read(&f, &id).await?;
    assert_eq!(detail["perRunRunners"], true);
    let created = audited(&f, &id, "runner_pool.created").await?;
    assert_eq!(created[0]["perRunRunners"], true, "{}", created[0]);
    let (_, listed) = send(&f, reqwest::Method::GET, "/api/v1/runner-pools", None).await?;
    let listed: Value = serde_json::from_str(&listed)?;
    let on = listed["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter(|item| item["perRunRunners"] == true)
        .map(|item| item["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(on, [json!(id)], "the list");

    for (delta, expected) in [
        (json!({}), true),
        (json!({"perRunRunners": false}), false),
        (json!({}), false),
    ] {
        let (status, answer) = put(&f, &id, &edit_of(&detail, &delta)?).await?;
        assert_eq!(status, StatusCode::OK, "{delta}: {answer}");
        assert_eq!(answer["rollingReplacement"], false, "{delta}: {answer}");
        assert_eq!(read(&f, &id).await?["perRunRunners"], expected, "{delta}");
        let updated = audited(&f, &id, "runner_pool.updated").await?;
        let latest = updated.last().context("an audited update")?;
        assert_eq!(latest["perRunRunners"], expected, "{delta}: {latest}");
    }
    Ok(())
}

/// Every pool operation of the published API description names the setting.
#[test]
fn the_openapi_spec_describes_the_per_run_setting_on_every_pool_operation() -> Result<()> {
    let spec: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/openapi/gridops-v1.json"
    )))?;
    let silent = [
        ("/api/v1/runner-pools", "get"),
        ("/api/v1/runner-pools", "post"),
        ("/api/v1/runner-pools/{pool_id}", "get"),
        ("/api/v1/runner-pools/{pool_id}", "put"),
    ]
    .into_iter()
    .filter(|(path, method)| {
        !spec["paths"][path][method]
            .to_string()
            .contains("`perRunRunners`")
    })
    .collect::<Vec<_>>();
    assert!(
        silent.is_empty(),
        "{silent:?} do not describe perRunRunners"
    );
    Ok(())
}

/// The registrations a stand-in GitHub accepted.
type Labels = Arc<Mutex<Vec<Vec<String>>>>;

async fn serve(app: Router) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(url)
}

/// GitHub as far as a just-in-time start needs it.
async fn github() -> Result<(String, Labels)> {
    let labels = Labels::default();
    let accepted = Arc::clone(&labels);
    let url = serve(
        Router::new()
            .route(
                "/app/installations/{id}/access_tokens",
                post(|| async {
                    Json(json!({ "token": "fake-token", "expires_at": "2099-01-01T00:00:00Z" }))
                }),
            )
            .route(
                "/orgs/{org}/actions/runners/generate-jitconfig",
                post(move |Json(body): Json<Value>| {
                    let accepted = Arc::clone(&accepted);
                    async move {
                        accepted
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(
                                serde_json::from_value(body["labels"].clone()).unwrap_or_default(),
                            );
                        let id = accepted
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .len();
                        Json(json!({
                            "runner": { "id": id, "name": body["name"], "status": "offline", "busy": false },
                            "encoded_jit_config": "jit",
                        }))
                    }
                }),
            ),
    )
    .await?;
    Ok((url, labels))
}

/// A runner manager that starts what it is asked for. While the switch is on,
/// each admission marks the pool as being deleted first, so the deletion comes
/// between the API's look at the pool and the row it records.
async fn manager(delete_at_admission: Arc<Mutex<Option<SqlitePool>>>) -> Result<String> {
    serve(
        Router::new()
            .route(
                "/v1/runners",
                get(|| async { Json(json!({ "runners": [] })) }).post(
                    |Json(body): Json<Value>| async move {
                        let id = format!("ctr-{}", body["runnerId"].as_str().unwrap_or_default());
                        Json(json!({ "id": id, "name": body["name"], "state": "running" }))
                    },
                ),
            )
            .route(
                "/v1/admissions",
                post(move || {
                    let database = delete_at_admission
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    async move {
                        if let Some(database) = database {
                            let _ = sqlx::query("UPDATE runner_pools SET state='deleting'")
                                .execute(&database)
                                .await;
                        }
                        Json(json!({ "leaseId": Uuid::new_v4() }))
                    }
                }),
            )
            .fallback(|| async { StatusCode::NO_CONTENT.as_u16().to_string() }),
    )
    .await
}

/// The runner the API starts on an operator's request stays the pool's plain
/// runner though the setting is on and a run waits for its own: the pool's
/// labels, no run, and the run still short of a runner. A pool whose deletion
/// began meanwhile still answers 409 and gets no runner (#402).
#[tokio::test]
async fn a_runner_the_api_starts_is_plain_and_counts_for_no_run() -> Result<()> {
    let deleting = Arc::new(Mutex::new(None));
    let (github, labels) = github().await?;
    let f = Fixture::start(
        Some(manager(Arc::clone(&deleting)).await?),
        vec![
            ("GRIDOPS_GITHUB_API_URL".into(), github),
            ("GITHUB_APP_ID".into(), "1".into()),
            ("GITHUB_APP_PRIVATE_KEY".into(), app_private_key()?),
        ],
        None,
    )
    .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
             VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
           INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
             VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
           INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,desired_count,max_count,autoscaling_enabled,created_at,updated_at)
             VALUES ('ci',1,'ci','organization','docker','["docker"]','["{LABEL}"]','runner:latest','runner:latest','',1,5,1,1,1);
           INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
           INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1);
           INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
             VALUES (100,10,'CI',1,'push','queued','a','https://github.com/octo-org/app/actions/runs/100',1,1,1,1);
           INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
             VALUES (1,100,'test','queued','["{LABEL}--run-100"]','https://github.com/octo-org/app/actions/runs/100/job/1',1,1);"#
    )))
    .execute(&f.database)
    .await?;
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('runner_pools') WHERE name='per_run_runners')",
    )
    .fetch_one(&f.database)
    .await?;
    assert!(known, "runner pools have no per-run setting");
    sqlx::query("UPDATE runner_pools SET per_run_runners=1")
        .execute(&f.database)
        .await?;
    let reconcile = async || {
        send(
            &f,
            reqwest::Method::POST,
            "/api/v1/runner-pools/ci/action",
            Some(json!({ "action": "reconcile" })),
        )
        .await
    };
    let (status, answer) = reconcile().await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let runners: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT status,target_run_id FROM runners")
            .fetch_all(&f.database)
            .await?;
    assert_eq!(runners, [("online".to_owned(), None)]);
    assert_eq!(
        *labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        [gridops_core::effective_runner_labels(
            "docker",
            &[LABEL.to_owned()],
            false
        )]
    );

    *deleting
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f.database.clone());
    sqlx::query("UPDATE runner_pools SET desired_count=2")
        .execute(&f.database)
        .await?;
    // The first runner's container is not in the manager's list, so it is
    // kept out of the way of the count.
    sqlx::query("DELETE FROM runners")
        .execute(&f.database)
        .await?;
    let (status, answer) = reconcile().await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runners")
        .fetch_one(&f.database)
        .await?;
    assert_eq!(rows, 0, "a runner was recorded for a pool being deleted");
    Ok(())
}

/// The desired count means plain runners only, and only the reconciler starts
/// the ones registered for one run. So the API's `reconcile` removes no plain
/// runner for a per-run runner that failed or works beside it, puts no plain
/// runner in the place of one whose container is gone, starts none in a pool
/// that per-run runners fill, and does not call a pool `draining` for them.
#[tokio::test]
async fn a_pool_reconcile_starts_no_plain_runner_in_a_per_run_runners_place() -> Result<()> {
    for (case, desired, max, minimum, runners, expected) in [
        (
            "a per-run runner is gone",
            1,
            5,
            0,
            "('plain','ci','plain','docker','online',NULL,NULL,NULL,1,1),
             ('for-run','ci','for-run','docker','online','gone',100,'self-hosted-linux-fast--run-100',2,2)",
            &["plain"][..],
        ),
        (
            "per-run runners fill the pool",
            2,
            2,
            1,
            "('for-run-a','ci','for-run-a','docker','online',NULL,100,'self-hosted-linux-fast--run-100',1,1),
             ('for-run-b','ci','for-run-b','docker','online',NULL,100,'self-hosted-linux-fast--run-100',2,2)",
            &["for-run-a", "for-run-b"][..],
        ),
        (
            "per-run runners work beside the plain one",
            1,
            5,
            0,
            "('plain','ci','plain','docker','online',NULL,NULL,NULL,1,1),
             ('for-run-a','ci','for-run-a','docker','online',NULL,100,'self-hosted-linux-fast--run-100',2,2),
             ('for-run-b','ci','for-run-b','docker','online',NULL,100,'self-hosted-linux-fast--run-100',3,3)",
            &["for-run-a", "for-run-b", "plain"][..],
        ),
    ] {
        let (github, labels) = github().await?;
        let f = Fixture::start(
            Some(manager(Arc::default()).await?),
            vec![
                ("GRIDOPS_GITHUB_API_URL".into(), github),
                ("GITHUB_APP_ID".into(), "1".into()),
                ("GITHUB_APP_PRIVATE_KEY".into(), app_private_key()?),
            ],
            None,
        )
        .await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
                 VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
               INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
               INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1);
               INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,desired_count,min_count,max_count,autoscaling_enabled,per_run_runners,created_at,updated_at)
                 VALUES ('ci',1,'ci','organization','docker','["docker"]','["{LABEL}"]','runner:latest','runner:latest','',{desired},{minimum},{max},1,1,1,1);
               INSERT INTO runners (id,pool_id,name,provider,status,container_id,target_run_id,target_run_label,created_at,updated_at)
                 VALUES {runners};"#
        )))
        .execute(&f.database)
        .await?;
        let (status, answer) = send(
            &f,
            reqwest::Method::POST,
            "/api/v1/runner-pools/ci/action",
            Some(json!({ "action": "reconcile" })),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{case}: {answer}");
        let left: Vec<String> =
            sqlx::query_scalar("SELECT id FROM runners WHERE deleted_at IS NULL ORDER BY id")
                .fetch_all(&f.database)
                .await?;
        assert_eq!(left, expected, "{case}: {answer}");
        let registered = labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        assert_eq!(registered, 0, "{case}: a runner was registered");
        let state: String = sqlx::query_scalar("SELECT state FROM runner_pools WHERE id='ci'")
            .fetch_one(&f.database)
            .await?;
        assert_ne!(state, "draining", "{case}");
    }
    Ok(())
}

/// The API's own pool actions replace and remove plain runners only: when a
/// runner for one run may go is the reconciler's to say, since it may have
/// accepted a job though it is not yet marked busy.
#[tokio::test]
async fn a_pool_action_leaves_per_run_runners_to_the_reconciler() -> Result<()> {
    for paused in [false, true] {
        let f = Fixture::new().await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
                 VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
               INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
               INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,desired_count,max_count,paused,configuration_version,created_at,updated_at)
                 VALUES ('ci',1,'ci','organization','docker','["docker"]','["{LABEL}"]','runner:latest',0,5,{paused},2,1,1);
               INSERT INTO runners (id,pool_id,name,status,configuration_version,target_run_id,target_run_label,created_at,updated_at)
                 VALUES ('plain','ci','plain','online',2,NULL,NULL,1,1),
                        ('for-run','ci','for-run','online',1,100,'{LABEL}--run-100',2,2);"#,
            paused = i64::from(paused),
        )))
        .execute(&f.database)
        .await?;
        let (status, answer) = send(
            &f,
            reqwest::Method::POST,
            "/api/v1/runner-pools/ci/action",
            Some(json!({ "action": "reconcile" })),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "paused: {paused}: {answer}");
        let left: Vec<String> =
            sqlx::query_scalar("SELECT id FROM runners WHERE deleted_at IS NULL")
                .fetch_all(&f.database)
                .await?;
        assert_eq!(left, ["for-run"], "paused: {paused}: {answer}");
    }
    Ok(())
}

/// The API's half of the pool's maximum. `scale` sets how many plain runners
/// the pool has, beside those registered for one run, and neither it nor
/// `reconcile` takes the pool over its maximum, `starting` runners counted.
#[tokio::test]
async fn plain_per_run_and_starting_runners_together_never_exceed_the_pool_maximum_or_the_machine_budget()
-> Result<()> {
    for (max, plain) in [(8, 3), (3, 1)] {
        let (github, _) = github().await?;
        let f = Fixture::start(
            Some(manager(Arc::default()).await?),
            vec![
                ("GRIDOPS_GITHUB_API_URL".into(), github),
                ("GITHUB_APP_ID".into(), "1".into()),
                ("GITHUB_APP_PRIVATE_KEY".into(), app_private_key()?),
            ],
            None,
        )
        .await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
                 VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
               INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
               INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1);
               INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,desired_count,min_count,max_count,autoscaling_enabled,per_run_runners,created_at,updated_at)
                 VALUES ('ci',1,'ci','organization','docker','["docker"]','["{LABEL}"]','runner:latest','runner:latest','',0,0,{max},1,1,1,1);
               INSERT INTO runners (id,pool_id,name,provider,status,target_run_id,target_run_label,created_at,updated_at)
                 VALUES ('for-run-a','ci','for-run-a','docker','online',100,'{LABEL}--run-100',1,1),
                        ('for-run-b','ci','for-run-b','docker','starting',100,'{LABEL}--run-100',2,2);"#
        )))
        .execute(&f.database)
        .await?;
        for (action, started) in [
            (json!({ "action": "scale", "desiredCount": 3 }), Some(plain)),
            (json!({ "action": "reconcile" }), None),
        ] {
            let (status, answer) = send(
                &f,
                reqwest::Method::POST,
                "/api/v1/runner-pools/ci/action",
                Some(action.clone()),
            )
            .await?;
            assert_eq!(status, StatusCode::OK, "max {max}, {action}: {answer}");
            let (all, plain): (i64, i64) = sqlx::query_as(
                "SELECT COUNT(*),COUNT(*) FILTER (WHERE target_run_id IS NULL) FROM runners
                  WHERE deleted_at IS NULL AND status IN ('starting','online','idle','busy','paused','stopped')",
            )
            .fetch_one(&f.database)
            .await?;
            assert!(all <= max, "max {max}, {action}: {all} runners");
            if let Some(started) = started {
                assert_eq!(plain, started, "max {max}, {action}: plain runners");
            }
        }
    }
    Ok(())
}
