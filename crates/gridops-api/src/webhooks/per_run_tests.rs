//! A `workflow_job` event raises a pool's desired count, which means its plain
//! runners, only for a plain label the pool serves. A job that asks for
//! `<pool label>--run-<run id>` (#409) raises no count: the next pass starts
//! its run's runner. Both over the label table every matcher is held to
//! (`testdata/per-run-labels.json`). Mounted from `webhooks.rs`.

use anyhow::{Context as _, Result};
use gridops_core::connect_database_path;
use serde::Deserialize;
use serde_json::json;

use super::process_workflow_job;

#[derive(Deserialize)]
struct LabelCase {
    name: String,
    pool: String,
    #[serde(default)]
    exclusive: bool,
    label: String,
    run: i64,
    served: bool,
}

#[tokio::test]
async fn a_queued_job_raises_a_pools_count_only_for_a_plain_label_it_serves() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-webhook-per-run-")
        .tempdir()?;
    let database = connect_database_path(&directory.path().join("gridops.sqlite")).await?;
    sqlx::raw_sql(
        r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
             VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
           INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
             VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
           INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,desired_count,max_count,autoscaling_enabled,created_at,updated_at)
             VALUES ('pool',1,'pool','organization','[]','runner:latest',0,5,1,1,1);"#,
    )
    .execute(&database)
    .await?;
    let table: Vec<LabelCase> =
        serde_json::from_str(include_str!("../../../../testdata/per-run-labels.json"))?;
    let mut wrong = Vec::new();
    for case in table {
        sqlx::raw_sql(
            "DELETE FROM workflow_jobs; DELETE FROM workflow_runs; DELETE FROM runner_pool_exclusive_labels;
             UPDATE runner_pools SET desired_count=0;",
        )
        .execute(&database)
        .await?;
        sqlx::query("UPDATE runner_pools SET labels=?")
            .bind(json!([case.pool]).to_string())
            .execute(&database)
            .await?;
        if case.exclusive {
            sqlx::query("INSERT INTO runner_pool_exclusive_labels (pool_id) VALUES ('pool')")
                .execute(&database)
                .await?;
        }
        // GitHub's job event is the first word of the run.
        let payload = json!({
            "repository": { "id": 10 },
            "workflow_job": {
                "id": 1, "run_id": case.run, "run_attempt": 1, "name": "test", "status": "queued",
                "labels": [case.label],
                "html_url": format!("https://github.com/octo-org/app/actions/runs/{}/job/1", case.run),
            }
        });
        let payload = payload.as_object().context("the payload")?;
        process_workflow_job(&database, Some("queued"), payload).await?;
        let desired: i64 = sqlx::query_scalar("SELECT desired_count FROM runner_pools")
            .fetch_one(&database)
            .await?;
        let for_a_run =
            gridops_core::per_run::requested_labels(std::slice::from_ref(&case.label), case.run)
                .run_label
                .is_some();
        if desired != i64::from(case.served && !for_a_run) {
            wrong.push(format!(
                "{} ({} on {}): {desired} runners wanted",
                case.name, case.label, case.pool
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    database.close().await;
    directory.close()?;
    Ok(())
}
