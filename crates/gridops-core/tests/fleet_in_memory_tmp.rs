//! #394: a pool can keep its runners' `/tmp` in memory (`inMemoryTmp`), so the throwaway files its
//! jobs write stay off the machine's disk. How the setting is saved, over a real migrated
//! database: off by default, kept by a client that doesn't know it (the web form), and refused
//! when the pool's memory limit has no room for the 1 GiB it may take, or for the size the pool
//! has set instead (`inMemoryTmpMib`, #502).
//!
//! How a saved setting reaches an agent is in `src/fleet/admission_tests.rs`.

use anyhow::{Context as _, Result};
use gridops_core::{
    connect_database_path,
    fleet::{
        FleetError,
        targets::{self, FleetSettingsInput},
    },
};
use serde_json::{Value, json};
use sqlx::SqlitePool;

/// One organization pool, `pool`, with a Docker image.
async fn database(directory: &tempfile::TempDir) -> Result<SqlitePool> {
    let pool = connect_database_path(&directory.path().join("db.sqlite")).await?;
    sqlx::raw_sql(
        r#"
        INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
          VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
        INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,created_at,updated_at)
          VALUES ('pool',1,'github','organization','docker','["docker"]','[]','runner:fixture','runner:fixture','',1,1);
        "#,
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

/// The pool's settings with `memory_mib` for each runner, on its one Docker platform (`platform`
/// is that platform's id once it exists). `tmp` left out is a client that doesn't know the option.
fn settings(
    platform: Option<&str>,
    memory_mib: u32,
    tmp: Option<bool>,
) -> Result<FleetSettingsInput> {
    let mut settings = json!({
        "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": memory_mib, "diskBytes": 0,
        "platforms": [{
            "id": platform, "runtimeKind": "docker", "executionOs": "linux", "architecture": "x64",
            "image": "runner:fixture",
        }],
    });
    if let Some(tmp) = tmp {
        settings["inMemoryTmp"] = json!(tmp);
    }
    serde_json::from_value(settings).context("a pool's settings don't take inMemoryTmp")
}

/// As [`settings`], with a size in MiB. `size` left out is a client that doesn't send one.
fn sized(
    platform: Option<&str>,
    memory_mib: u32,
    tmp: Option<bool>,
    size: Option<u32>,
) -> Result<FleetSettingsInput> {
    let mut settings = serde_json::to_value(settings(platform, memory_mib, tmp)?)?;
    if let Some(size) = size {
        settings["inMemoryTmpMib"] = json!(size);
    }
    serde_json::from_value(settings).context("a pool's settings don't take inMemoryTmpMib")
}

/// The size `GET` returns for the pool.
async fn stored_size(pool: &SqlitePool) -> Result<Value> {
    let settings = targets::pool_fleet(pool, "pool").await?.context("saved")?;
    Ok(serde_json::to_value(settings)?["inMemoryTmpMib"].clone())
}

/// What `GET` returns for the pool: whether it is on, its platform's id and revision.
async fn stored(pool: &SqlitePool) -> Result<(Value, String, i64)> {
    let settings = targets::pool_fleet(pool, "pool").await?.context("saved")?;
    let platform = settings.platforms.first().context("one platform")?;
    let (id, revision) = (platform.id.clone(), platform.revision);
    Ok((
        serde_json::to_value(settings)?["inMemoryTmp"].clone(),
        id,
        revision,
    ))
}

/// Acceptance: off by default, on when asked, and turned off again. A platform's revision moves
/// with the setting, so a runner already queued is asked for again with the new one, and only then.
/// What is stored for a pool with the option off is what an API from before #394 reads: a setting
/// left behind would make that API, after a rollback, refuse the pool's profile. A Docker network
/// set on the profile stays through all of it.
#[tokio::test]
async fn a_pools_in_memory_tmp_is_off_until_turned_on_and_can_be_turned_off() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = database(&directory).await?;
    let network = r#"{"network":"ci-net"}"#;
    let config = || {
        sqlx::query_scalar::<_, String>(
            "SELECT config_json FROM pool_execution_profiles WHERE pool_id='pool'",
        )
        .fetch_one(&pool)
    };

    targets::save_pool_fleet(&pool, "pool", &settings(None, 4096, None)?).await?;
    let (on, id, first) = stored(&pool).await?;
    assert_eq!(on, false, "a new pool has it off");
    sqlx::query("UPDATE pool_execution_profiles SET config_json=? WHERE pool_id='pool'")
        .bind(network)
        .execute(&pool)
        .await?;

    let save = |tmp| {
        let (pool, id) = (&pool, id.as_str());
        async move {
            targets::save_pool_fleet(pool, "pool", &settings(Some(id), 4096, tmp)?).await?;
            let (on, _, revision) = stored(pool).await?;
            anyhow::Ok((on, revision))
        }
    };
    assert_eq!(save(Some(true)).await?, (json!(true), first + 1));
    assert_eq!(
        serde_json::from_str::<Value>(&config().await?)?["network"],
        "ci-net"
    );
    assert_eq!(
        save(Some(true)).await?,
        (json!(true), first + 1),
        "saving the same settings changes nothing"
    );
    assert_eq!(
        save(None).await?,
        (json!(true), first + 1),
        "a client that leaves it out keeps it"
    );
    assert_eq!(save(Some(false)).await?, (json!(false), first + 2));
    assert_eq!(config().await?, network, "nothing of it is left behind");
    pool.close().await;
    Ok(())
}

/// Acceptance: a cap that doesn't fit is refused, naming memory, and nothing is saved. `/tmp` may
/// take 1 GiB of the runner's own memory, and at most half of it, so the pool needs 2 GiB. The
/// check is on what the save would leave: lowering the memory of a pool that has it on is refused
/// too, even by a client that leaves the option out.
#[tokio::test]
async fn an_in_memory_tmp_the_pools_memory_has_no_room_for_is_refused() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = database(&directory).await?;
    let refused = |result: Result<targets::FleetSettings, FleetError>| {
        assert!(
            matches!(&result, Err(FleetError::InvalidRequest(why)) if why.contains("memory")),
            "{result:?}"
        );
    };

    refused(targets::save_pool_fleet(&pool, "pool", &settings(None, 2047, Some(true))?).await);
    assert!(targets::pool_fleet(&pool, "pool").await?.is_none());

    targets::save_pool_fleet(&pool, "pool", &settings(None, 2048, Some(true))?).await?;
    let (on, id, revision) = stored(&pool).await?;
    assert_eq!(on, true);
    refused(targets::save_pool_fleet(&pool, "pool", &settings(Some(&id), 1024, None)?).await);
    assert_eq!(stored(&pool).await?, (json!(true), id.clone(), revision));

    targets::save_pool_fleet(&pool, "pool", &settings(Some(&id), 1024, Some(false))?).await?;
    assert_eq!(stored(&pool).await?.0, false);
    pool.close().await;
    Ok(())
}

/// #502: the size is 1024 MiB until the pool sets one, and then stays through saves that leave it
/// out, also while the option is off. A platform's revision moves with the size, as it does with
/// the option, and only then. The profile's own configuration holds nothing new: an API from
/// before #502 refuses a key it doesn't know there, which would stop the pool after a rollback.
#[tokio::test]
async fn a_pools_in_memory_tmp_size_is_1024_until_set_and_kept_when_left_out() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = database(&directory).await?;
    targets::save_pool_fleet(&pool, "pool", &settings(None, 8192, Some(true))?).await?;
    let (_, id, first) = stored(&pool).await?;
    assert_eq!(stored_size(&pool).await?, 1024, "no size was ever set");

    let save = |memory_mib, tmp, size| {
        let (pool, id) = (&pool, id.as_str());
        async move {
            targets::save_pool_fleet(pool, "pool", &sized(Some(id), memory_mib, tmp, size)?)
                .await?;
            let (on, _, revision) = stored(pool).await?;
            anyhow::Ok((on, stored_size(pool).await?, revision))
        }
    };
    let set = (json!(true), json!(2048), first + 1);
    assert_eq!(save(8192, Some(true), Some(2048)).await?, set);
    assert_eq!(save(8192, Some(true), Some(2048)).await?, set, "no change");
    assert_eq!(save(8192, None, None).await?, set, "left out, it is kept");
    let config: String =
        sqlx::query_scalar("SELECT config_json FROM pool_execution_profiles WHERE pool_id='pool'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&config)?,
        json!({"in_memory_tmp": true})
    );

    // Off, the kept size needs no room: the pool's memory can go below twice of it.
    let (on, size, _) = save(1024, Some(false), None).await?;
    assert_eq!((on, size), (json!(false), json!(2048)));
    let (on, size, _) = save(8192, Some(true), None).await?;
    assert_eq!((on, size), (json!(true), json!(2048)));
    pool.close().await;
    Ok(())
}

/// #502: a size may take up to half of the runner's memory, and never be zero, which a tmpfs reads
/// as no limit. What the save would leave is judged with the pool's own size, not with 1024: a pool
/// set to 2048 can't go below 4096 MiB of memory. A refused save changes nothing.
#[tokio::test]
async fn an_in_memory_tmp_size_of_zero_or_over_half_the_memory_is_refused() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = database(&directory).await?;
    targets::save_pool_fleet(&pool, "pool", &sized(None, 4096, Some(true), Some(2048))?).await?;
    let (_, id, _) = stored(&pool).await?;
    let before = stored(&pool).await?;

    for (why, memory_mib, tmp, size) in [
        ("zero", 4096, Some(true), Some(0)),
        ("zero, with the option off", 4096, Some(false), Some(0)),
        ("over half", 4096, Some(true), Some(2049)),
        (
            "the kept size is over half of less memory",
            4095,
            None,
            None,
        ),
    ] {
        let result =
            targets::save_pool_fleet(&pool, "pool", &sized(Some(&id), memory_mib, tmp, size)?)
                .await;
        assert!(
            matches!(result, Err(FleetError::InvalidRequest(_))),
            "{why}: {result:?}"
        );
        assert_eq!(stored(&pool).await?, before, "{why}");
        assert_eq!(stored_size(&pool).await?, 2048, "{why}");
    }

    // Half fits, also on a runner too small for the default 1024.
    targets::save_pool_fleet(&pool, "pool", &sized(Some(&id), 1024, None, Some(512))?).await?;
    assert_eq!(stored_size(&pool).await?, 512);
    pool.close().await;
    Ok(())
}
