//! Pools that run on fleet machines only. What a mixed pool does for the turn of a
//! plain job ahead of a run (#432) is not for them: they go on as they did.

use super::blocked_starts::{add_platform, job_on, number, removed, warm_fleet};
use super::*;

/// The pool is full of warm runners, one or more of them idle for good, and older plain
/// jobs are ahead of a run. In the pass that gives one up it is for the run, and no
/// plain runner is asked for beyond the desired count.
///
/// The jobs: some that idle runners take, but `queue_scale_factor` 2 asks for more, also
/// with the last one short of a runner of its own then; and one for another platform.
#[tokio::test]
async fn a_warm_runner_goes_for_the_run_and_for_no_older_plain_job() -> Result<()> {
    let mut wrong = Vec::new();
    for (what, warm, jobs, factor, label) in [
        ("two jobs, three runners", 3, 2, 2, LABEL.to_owned()),
        ("three jobs, four runners", 4, 3, 2, LABEL.to_owned()),
        ("another platform", 2, 1, 1, format!("{LABEL}\",\"arm64")),
    ] {
        let (fleet, runners) = warm_fleet(warm, warm, usize::try_from(warm)?).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        add_platform(database, false, 8000).await?;
        let older = (0..jobs)
            .map(|index| job(2000 + index, 200, 30, &label))
            .collect::<String>();
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET queue_scale_factor={factor},idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 {}{older}{}{}",
                run(200, "pull_request", "topic"),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "x64")
            ),
        )
        .await?;
        later(database, PAST_GRACE).await?;
        seen_listening(&fleet.setup).await?;
        fleet.pass().await?;
        let mut gone = 0;
        for runner in &runners {
            gone += usize::from(removed(database, runner).await?);
        }
        let plain = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL",
        )
        .await?;
        if (gone, plain) != (1, warm) {
            wrong.push(format!(
                "{what}: (warm runners gone, plain runners so far) is {:?}",
                (gone, plain)
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}
