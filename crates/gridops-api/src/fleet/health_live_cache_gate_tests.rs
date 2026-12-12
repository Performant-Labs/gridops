//! #344 (a), "Concern seam" (c): `collect_live` reads the latest cache-gate
//! scan (migration 0061's `cache_gate_scans` and `cache_gate_findings`) and
//! adds exactly the concerns `gridops_core::cache_gate::concerns` maps those
//! rows to. They are live concerns, so they show in every window. The
//! tables cascade from `repositories`: a repository that is gone takes its
//! concerns with it.

use anyhow::Result;
use gridops_core::cache_gate::{StoredFinding, Unscanned, concerns};
use gridops_core::fleet_health::{Concern, testdata};

use super::health_live::collect_live;

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 86_400_000;
const OTHER: i64 = 9_101;

fn cache_gate(mut concerns: Vec<Concern>) -> Vec<Concern> {
    concerns.retain(|concern| concern.key.starts_with("cache-gate"));
    concerns.sort_by(|a, b| a.key.cmp(&b.key));
    concerns
}

#[tokio::test]
async fn the_live_concerns_are_the_latest_cache_gate_scan_mapped() -> Result<()> {
    let directory_temp = tempfile::Builder::new()
        .prefix("gridops-live-cache-gate-")
        .tempdir()?;
    let directory = directory_temp.path().to_path_buf();
    let db = gridops_core::connect_database_path(&directory.join("db.sqlite")).await?;
    let fleet = testdata::seed_fleet(&db).await?;
    sqlx::query(
        "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
         VALUES (?,?,'acme','other','acme/other',1,'main','https://github.test/acme/other',1,1,1)",
    )
    .bind(OTHER)
    .bind(fleet.installation_id)
    .execute(&db)
    .await?;
    let (seen, failed_since) = (NOW - 3 * DAY, NOW - 2 * DAY);
    let message = "CG2 .github/workflows/ci.yml job build step 0: setup-node turns its package-manager cache on (v5+ does when package-manager-cache is left out). Set package-manager-cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}, or false.";
    sqlx::query(
        "INSERT INTO cache_gate_scans (repository_id,scanned_at,outcome,reason,unscanned_since)
         VALUES (?1,?3,'scanned',NULL,NULL),(?2,?3,'unscanned','GitHub answered 404 Not Found',?4)",
    )
    .bind(fleet.repository_id)
    .bind(OTHER)
    .bind(NOW - DAY)
    .bind(failed_since)
    .execute(&db)
    .await?;
    sqlx::query(
        "INSERT INTO cache_gate_findings (repository_id,file,job,step,rule,message,first_seen_at)
         VALUES (?1,'.github/workflows/ci.yml','build',0,'CG2',?2,?3),
                (?1,'.github/workflows/broken.yml',NULL,NULL,'parse-error','mapping values are not allowed in this context at line 3 column 9',?3)",
    )
    .bind(fleet.repository_id)
    .bind(message)
    .bind(seen)
    .execute(&db)
    .await?;
    let finding =
        |file: &str, job: Option<&str>, step: Option<i64>, rule: &str, text: &str| StoredFinding {
            repository: fleet.repository.clone(),
            file: file.to_owned(),
            job: job.map(ToOwned::to_owned),
            step,
            rule: rule.to_owned(),
            message: text.to_owned(),
            first_seen_at: seen,
        };
    let stored = [
        finding(
            ".github/workflows/ci.yml",
            Some("build"),
            Some(0),
            "CG2",
            message,
        ),
        finding(
            ".github/workflows/broken.yml",
            None,
            None,
            "parse-error",
            "mapping values are not allowed in this context at line 3 column 9",
        ),
    ];
    let unscanned = [Unscanned {
        repository: "acme/other".to_owned(),
        reason: "GitHub answered 404 Not Found".to_owned(),
        since: failed_since,
    }];

    let live = cache_gate(collect_live(&db, NOW).await?.2);
    let expected = cache_gate(concerns(&stored, &unscanned));
    assert_eq!(expected.len(), 3, "{expected:#?}");
    assert_eq!(live, expected);

    sqlx::query("DELETE FROM repositories WHERE id=?")
        .bind(OTHER)
        .execute(&db)
        .await?;
    let live = cache_gate(collect_live(&db, NOW).await?.2);
    assert_eq!(
        live,
        cache_gate(concerns(&stored, &[])),
        "a deleted repository's rows cascade away"
    );

    db.close().await;
    directory_temp.close()?;
    Ok(())
}
