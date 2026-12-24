//! A runner GitHub gives no answer about does not hold up waiting work without a
//! limit (#434), and is never removed for it: it may have a job.
//!
//! On the parent's full machine, by whole passes a minute apart.

use super::*;
use gridops_core::pool_room_for_runs;

const LATE: &str = "runner.github_unanswered";
const LIMIT: &str = "runner.github_unanswered_limit";
const ANSWERED: &str = "runner.github_answered";

/// A full machine with `count` idle runners, and work that waits for a place.
async fn waiting(count: usize) -> Result<Full> {
    let full = Full::new(count).await?;
    full.let_work_wait().await?;
    Ok(full)
}

/// GitHub answers `status` when asked about `runner`, and to remove it.
fn fails(full: &Full, runner: usize, status: u16) {
    removal_answers(full, runner, status, "It broke");
    locked(&full.github().runner_answers).insert(
        full.runners[runner].path.clone(),
        (status, json!({ "message": "It broke" })),
    );
}

/// GitHub answers `status` when asked to remove the registration of `runner`.
fn removal_answers(full: &Full, runner: usize, status: u16, message: &str) {
    locked(&full.github().removal_answers).insert(
        full.runners[runner].path.clone(),
        (status, json!({ "message": message })),
    );
}

/// From now on GitHub removes the registration of `runner` when asked to.
fn removes(full: &Full, runner: usize) {
    locked(&full.github().removal_answers).remove(&full.runners[runner].path);
}

/// `minutes` passes, a minute apart.
async fn minutes(full: &Full, minutes: usize) -> Result<()> {
    for _ in 0..minutes {
        wait(full.database(), 1).await?;
        full.fleet.pass().await?;
    }
    Ok(())
}

/// The events about the runner that this is about, oldest first.
async fn events(full: &Full, runner: usize) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT event FROM runner_events WHERE runner_id=? AND event LIKE 'runner.github_%'
          ORDER BY created_at,rowid",
    )
    .bind(&full.runners[runner].id)
    .fetch_all(full.database())
    .await?)
}

async fn room(full: &Full) -> Result<i64> {
    Ok(pool_room_for_runs(full.database(), "pool-gh").await?)
}

/// The pool may have fifteen runners; none of the idle ones is busy.
const ALL: i64 = 15;

/// GitHub answers other questions, and fails about one runner only. After five
/// minutes the operator is told, after ten its place is no room for a run any
/// more; once each. The runner stays. When GitHub answers again, it counts again.
#[tokio::test]
async fn a_runner_github_fails_about_stops_being_room_after_ten_minutes_and_stays() -> Result<()> {
    for status in [500, 502, 403] {
        let full = waiting(1).await?;
        fails(&full, 0, status);
        minutes(&full, 4).await?;
        assert_eq!(events(&full, 0).await?, Vec::<String>::new(), "{status}");
        minutes(&full, 4).await?;
        assert_eq!(events(&full, 0).await?, [LATE], "{status}, 8 minutes");
        assert_eq!(room(&full).await?, ALL, "{status}, 8 minutes");
        minutes(&full, 5).await?;
        assert_eq!(
            events(&full, 0).await?,
            [LATE, LIMIT],
            "{status}, 13 minutes"
        );
        assert_eq!(room(&full).await?, ALL - 1, "{status}, 13 minutes");
        minutes(&full, 15).await?;
        assert_eq!(
            events(&full, 0).await?,
            [LATE, LIMIT],
            "{status}: told once"
        );
        assert_eq!(full.in_service().await?, [0], "{status}: it may have a job");
        assert_eq!(full.removals(), Vec::<String>::new(), "{status}");
        let message: String = sqlx::query_scalar("SELECT message FROM runner_events WHERE event=?")
            .bind(LIMIT)
            .fetch_one(full.database())
            .await?;
        assert!(
            message.contains(&full.runners[0].name) && message.contains("It broke"),
            "{message}"
        );

        shows(full.github(), &full.runners[0], "online", true);
        minutes(&full, 2).await?;
        assert_eq!(events(&full, 0).await?, [LATE, LIMIT, ANSWERED], "{status}");
        assert_eq!(room(&full).await?, ALL, "{status}, answered");
        full.finish().await?;
    }
    Ok(())
}

/// GitHub answers nothing, or limits the rate, for an hour. That says nothing about
/// any runner: none is marked or removed, and all count as before.
#[tokio::test]
async fn an_outage_or_a_rate_limit_marks_no_runner_however_long() -> Result<()> {
    for (status, limited) in [(503, false), (429, false), (403, true)] {
        let full = waiting(2).await?;
        *locked(&full.github().outage) = Some(("/", status, limited));
        minutes(&full, 60).await?;
        let why = format!("{status}, rate limit headers: {limited}");
        for runner in 0..2 {
            assert_eq!(events(&full, runner).await?, Vec::<String>::new(), "{why}");
        }
        assert_eq!(room(&full).await?, ALL, "{why}");
        assert_eq!(full.in_service().await?, [0, 1], "{why}");
        assert_eq!(full.removals(), Vec::<String>::new(), "{why}");
        full.finish().await?;
    }
    Ok(())
}

/// A rate limit on the question about the runner says nothing about it, though
/// GitHub answers the next question.
#[tokio::test]
async fn a_rate_limit_on_the_question_itself_does_not_count() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 429);
    minutes(&full, 20).await?;
    assert_eq!(events(&full, 0).await?, Vec::<String>::new(), "429");
    // A secondary limit without the headers, which only its text tells.
    locked(&full.github().runner_answers).insert(
        full.runners[0].path.clone(),
        (
            403,
            json!({ "message": "You have exceeded a secondary rate limit" }),
        ),
    );
    minutes(&full, 20).await?;
    assert_eq!(events(&full, 0).await?, Vec::<String>::new(), "secondary");
    assert_eq!(room(&full).await?, ALL);
    full.finish().await
}

/// The clock stands still during an outage and goes on after it.
#[tokio::test]
async fn an_outage_in_between_does_not_count_and_does_not_start_the_clock_again() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 8).await?;
    assert_eq!(events(&full, 0).await?, [LATE]);
    *locked(&full.github().outage) = Some(("/", 503, false));
    minutes(&full, 40).await?;
    assert_eq!(events(&full, 0).await?, [LATE], "40 minutes of outage");
    assert_eq!(room(&full).await?, ALL);
    *locked(&full.github().outage) = None;
    minutes(&full, 6).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT], "6 minutes after it");
    full.finish().await
}

/// A restart keeps what the operator was told: a marked runner stays marked, and
/// one that was reported needs the other five minutes only.
#[tokio::test]
async fn a_restart_goes_on_from_the_last_event() -> Result<()> {
    let mut full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 8).await?;
    assert_eq!(events(&full, 0).await?, [LATE]);
    full.fleet.setup.app.sightings = Arc::default();
    minutes(&full, 3).await?;
    assert_eq!(
        events(&full, 0).await?,
        [LATE],
        "3 minutes after the restart"
    );
    minutes(&full, 5).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT]);

    full.fleet.setup.app.sightings = Arc::default();
    minutes(&full, 3).await?;
    assert_eq!(room(&full).await?, ALL - 1, "marked across a restart");
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT], "and not told again");
    shows(full.github(), &full.runners[0], "online", true);
    minutes(&full, 2).await?;
    assert_eq!(room(&full).await?, ALL, "answered after a restart");
    full.finish().await
}

/// A suspended installation, by GitHub's own word about it or by its webhook's, is
/// not waited for. The text of the refusal alone is not enough.
#[tokio::test]
async fn a_suspended_installation_is_known_from_its_status_not_from_the_error() -> Result<()> {
    for (source, at_once) in [
        ("GitHub", true),
        ("the webhook", true),
        ("the text", false),
        ("a webhook GitHub contradicts", false),
    ] {
        let full = waiting(1).await?;
        locked(&full.github().runner_answers).insert(
            full.runners[0].path.clone(),
            (
                403,
                json!({ "message": "This installation has been suspended" }),
            ),
        );
        removal_answers(&full, 0, 403, "This installation has been suspended");
        match source {
            "GitHub" => {
                locked(&full.github().pages).insert(
                    "/app/installations/1".into(),
                    json!({ "id": 1, "account": null, "target_type": "Organization",
                        "repository_selection": "all", "suspended_at": "2026-12-24T00:00:00Z" }),
                );
            }
            "the webhook" => {
                sql(
                    full.database(),
                    "UPDATE installations SET suspended_at=1 WHERE id=1",
                )
                .await?;
            }
            "the text" => {}
            _ => {
                sql(
                    full.database(),
                    "UPDATE installations SET suspended_at=1 WHERE id=1",
                )
                .await?;
                locked(&full.github().pages).insert(
                    "/app/installations/1".into(),
                    json!({ "id": 1, "account": null, "target_type": "Organization",
                        "repository_selection": "all", "suspended_at": null }),
                );
            }
        }
        minutes(&full, 2).await?;
        let told = events(&full, 0).await?;
        assert_eq!(told == [LIMIT], at_once, "{source}: {told:?}");
        assert_eq!(full.in_service().await?, [0], "{source}");
        assert_eq!(full.removals(), Vec::<String>::new(), "{source}");
        full.finish().await?;
    }
    Ok(())
}

/// Nothing waits here any more, which is what the mark is for: the run went to
/// another pool. GitHub is still asked, or the pool would have lost the place.
#[tokio::test]
async fn a_marked_runner_is_asked_about_when_nothing_waits_any_more() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 13).await?;
    assert_eq!(room(&full).await?, ALL - 1);
    want(full.database(), 1).await?;
    sql(
        full.database(),
        "UPDATE workload_intents SET status='cancelled' WHERE status='queued';
         UPDATE workflow_jobs SET status='completed',conclusion='cancelled',completed_at=updated_at;",
    )
    .await?;
    shows(full.github(), &full.runners[0], "online", false);
    minutes(&full, 2).await?;
    assert_eq!(room(&full).await?, ALL);
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT, ANSWERED]);
    assert_eq!(full.in_service().await?, [0]);
    full.finish().await
}

/// The machine reports the container of a marked runner gone. The runner leaves by
/// the usual way: its capacity is free once the machine has cleaned up, not before,
/// and the pool has all its room again.
#[tokio::test]
async fn a_marked_runner_whose_container_is_gone_leaves_as_any_other() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 13).await?;
    assert_eq!(room(&full).await?, ALL - 1);
    let (fleet, placement) = (&full.fleet, full.placements[0]);
    let held =
        "SELECT COUNT(*) FROM capacity_allocations WHERE placement_id=? AND released_at IS NULL";
    let holds = || async {
        anyhow::Ok(
            sqlx::query_scalar::<_, i64>(held)
                .bind(placement.to_string())
                .fetch_one(full.database())
                .await?,
        )
    };
    fleet
        .failed(
            placement,
            "inspect",
            gridops_core::fleet::protocol::outcomes::FailureCode::ResourceUnavailable,
            None,
        )
        .await?;
    minutes(&full, 1).await?;
    assert_eq!(full.in_service().await?, Vec::<usize>::new());
    assert!(holds().await? > 0, "nothing has been cleaned up yet");
    fleet.cleaned(placement).await?;
    minutes(&full, 1).await?;
    assert_eq!(holds().await?, 0);
    assert_eq!(room(&full).await?, ALL);
    full.finish().await
}

/// GitHub doesn't accept `GridOps` itself: the question gets a `401`, or there is no
/// token to ask with. That concerns every runner, so it marks none.
#[tokio::test]
async fn credentials_github_does_not_accept_mark_no_runner() -> Result<()> {
    for what in ["the question", "the token"] {
        let full = waiting(2).await?;
        if what == "the question" {
            fails(&full, 0, 401);
            fails(&full, 1, 401);
        } else {
            // Another App, so that the token of the first one is not used.
            sql(
                full.database(),
                "UPDATE runtime_secrets SET value='2' WHERE key='github.app_id'",
            )
            .await?;
            *locked(&full.github().outage) =
                Some(("/app/installations/1/access_tokens", 403, false));
        }
        minutes(&full, 20).await?;
        for runner in 0..2 {
            assert_eq!(events(&full, runner).await?, Vec::<String>::new(), "{what}");
        }
        assert_eq!(room(&full).await?, ALL, "{what}");
        assert_eq!(full.in_service().await?, [0, 1], "{what}");
        full.finish().await?;
    }
    Ok(())
}

/// The question whether GitHub works hangs. That takes nothing from the question
/// about the runner, whose own answer ends the matter.
#[tokio::test]
async fn a_list_that_hangs_does_not_keep_the_runner_from_being_asked_about() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    locked(&full.github().hangs_about).push("/orgs/octo-org/actions/runners".into());
    minutes(&full, 2).await?;
    let asked = || locked(&full.github().runners_asked).len();
    let before = asked();
    shows(full.github(), &full.runners[0], "online", false);
    minutes(&full, 1).await?;
    assert_eq!(asked(), before + 1);
    assert!(
        full.fleet.setup.app.sightings.listens(&full.runners[0].id),
        "its answer was heard"
    );
    full.finish().await
}

/// Nobody has asked about a runner for hours after the first warning. The next
/// failures start from the beginning, with a warning of their own.
#[tokio::test]
async fn an_old_warning_does_not_shorten_the_next_limit() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 8).await?;
    assert_eq!(events(&full, 0).await?, [LATE]);
    wait(full.database(), 180).await?;
    minutes(&full, 4).await?;
    assert_eq!(events(&full, 0).await?, [LATE], "4 minutes");
    minutes(&full, 4).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LATE], "8 minutes");
    minutes(&full, 5).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LATE, LIMIT], "13 minutes");
    full.finish().await
}

async fn holds_capacity(full: &Full, runner: usize) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM capacity_allocations WHERE placement_id=? AND released_at IS NULL)",
    )
    .bind(full.placements[runner].to_string())
    .fetch_one(full.database())
    .await?)
}

/// GitHub fails about the runner but removes its registration, which it refuses
/// while a job runs: that proves it idle. It goes, not before the ten minutes, and
/// its machine's capacity is free only once the machine has cleaned up.
#[tokio::test]
async fn a_marked_runner_goes_once_github_removes_its_registration() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    removes(&full, 0);
    minutes(&full, 8).await?;
    assert_eq!(full.in_service().await?, [0], "8 minutes");
    assert_eq!(
        full.removals(),
        Vec::<String>::new(),
        "8 minutes: not asked"
    );
    minutes(&full, 5).await?;
    assert_eq!(full.in_service().await?, Vec::<usize>::new());
    assert!(full.removals().contains(&full.runners[0].path));
    assert!(
        holds_capacity(&full, 0).await?,
        "the container may still run"
    );
    full.fleet.cleaned(full.placements[0]).await?;
    minutes(&full, 1).await?;
    assert!(!holds_capacity(&full, 0).await?);
    full.finish().await
}

/// Anything but a removal proves nothing, `404` included, which GitHub also says of
/// what it does not show. A refusal because of a job says that the runner is busy.
#[tokio::test]
async fn a_marked_runner_stays_unless_github_really_removed_it() -> Result<()> {
    for (status, message) in [
        (404, "Not Found"),
        (403, "Resource not accessible by integration"),
        (500, "It broke"),
        (422, "Validation failed"),
        (
            422,
            "Runner \"x\" is currently running a job and cannot be deleted.",
        ),
    ] {
        let full = waiting(1).await?;
        fails(&full, 0, 500);
        removal_answers(&full, 0, status, message);
        minutes(&full, 20).await?;
        assert_eq!(full.in_service().await?, [0], "{status} {message}");
        assert!(holds_capacity(&full, 0).await?, "{status} {message}");
        let busy: bool = sqlx::query_scalar("SELECT busy FROM runners WHERE id=?")
            .bind(&full.runners[0].id)
            .fetch_one(full.database())
            .await?;
        assert_eq!(
            busy,
            message.contains("running a job"),
            "{status} {message}"
        );
        full.finish().await?;
    }
    Ok(())
}

/// A runner that an open job names is not even tried.
#[tokio::test]
async fn a_marked_runner_an_open_job_names_is_not_tried() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 13).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT]);
    sql(full.database(), &queued_job(77, 10, r#"["self-hosted"]"#)).await?;
    job_started_on(full.database(), 77, &full.runners[0].name).await?;
    removes(&full, 0);
    minutes(&full, 5).await?;
    assert_eq!(full.removals(), Vec::<String>::new());
    assert_eq!(full.in_service().await?, [0]);
    full.finish().await
}

/// Two marked runners don't go in the same pass.
#[tokio::test]
async fn one_marked_runner_goes_in_a_pass() -> Result<()> {
    let full = waiting(2).await?;
    fails(&full, 0, 500);
    fails(&full, 1, 500);
    minutes(&full, 13).await?;
    for runner in 0..2 {
        assert_eq!(events(&full, runner).await?, [LATE, LIMIT], "{runner}");
        removes(&full, runner);
    }
    minutes(&full, 1).await?;
    assert_eq!(full.in_service().await?.len(), 1, "after one pass");
    minutes(&full, 1).await?;
    assert_eq!(full.in_service().await?, Vec::<usize>::new(), "after two");
    full.finish().await
}

/// GitHub never answers the question whether it removes the registration. The pass
/// goes on after a few seconds, and the runner and its capacity stay.
#[tokio::test]
async fn a_marked_runner_stays_when_its_removal_gets_no_answer() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 13).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT]);
    removal_answers(&full, 0, 0, "");
    for round in 1..=2 {
        wait(full.database(), 1).await?;
        full.fleet.fresh().await?;
        let began = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(30), run_pass(&full.fleet.setup.app)).await?;
        assert!(
            began.elapsed() >= Duration::from_secs(5),
            "pass {round} did not ask GitHub to remove it"
        );
        assert_eq!(full.in_service().await?, [0], "pass {round}");
        assert!(holds_capacity(&full, 0).await?, "pass {round}");
    }
    full.finish().await
}

/// GitHub is asked to remove the registration once, not again by the removal that
/// follows, which would wait for a GitHub that is known to fail about this runner.
#[tokio::test]
async fn a_registration_is_removed_once() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    removes(&full, 0);
    minutes(&full, 13).await?;
    assert_eq!(full.in_service().await?, Vec::<usize>::new());
    assert_eq!(full.removals(), std::slice::from_ref(&full.runners[0].path));
    full.finish().await
}

/// GitHub never removes the registration of one marked runner. That does not keep
/// it from being asked about the other one, whichever of the two that is.
#[tokio::test]
async fn a_marked_runner_that_never_goes_does_not_block_another() -> Result<()> {
    for stuck in 0..2 {
        let full = waiting(2).await?;
        fails(&full, 0, 500);
        fails(&full, 1, 500);
        removes(&full, 1 - stuck);
        minutes(&full, 16).await?;
        assert_eq!(full.in_service().await?, [stuck]);
        full.finish().await?;
    }
    Ok(())
}

/// A plain job that has just been queued keeps the marked runner too: GitHub may
/// be giving it to that runner. After two minutes it does not any more.
#[tokio::test]
async fn a_new_job_it_could_take_keeps_a_marked_runner() -> Result<()> {
    let full = waiting(1).await?;
    fails(&full, 0, 500);
    minutes(&full, 13).await?;
    assert_eq!(events(&full, 0).await?, [LATE, LIMIT]);
    sql(full.database(), &queued_job(77, 10, r#"["self-hosted"]"#)).await?;
    sql(
        full.database(),
        &format!(
            "UPDATE workflow_jobs SET created_at={0},updated_at={0} WHERE id=77",
            now_millis()
        ),
    )
    .await?;
    removes(&full, 0);
    minutes(&full, 1).await?;
    assert_eq!(full.in_service().await?, [0], "the job is a minute old");
    minutes(&full, 4).await?;
    assert_eq!(full.in_service().await?, Vec::<usize>::new());
    full.finish().await
}
