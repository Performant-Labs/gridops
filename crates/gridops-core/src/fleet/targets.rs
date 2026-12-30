//! CI targets and pool execution profiles.
//!
//! Every GitHub repository and organization `GridOps` knows about gets a stable
//! fleet target, so hosts can be granted targets and profiles can name them.
//! A pool runs on fleet hosts when it has an enabled execution profile; the
//! profile covers the pool's repositories (or its organization).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sqlx::{Row as _, SqliteConnection, SqliteExecutor, SqlitePool};
use uuid::Uuid;

use crate::{
    PerRunModes,
    autoscaling::FleetQueuedJob,
    now_millis,
    retention::{BATCH_PAUSE, BATCH_SIZE},
    validate_per_run_mode,
};

use super::{
    FleetError,
    domain::{CiTarget, ExternalId},
    protocol::agent::{DEFAULT_IN_MEMORY_TMP_MIB, RunnerMode, in_memory_tmp_fits},
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSummary {
    pub id: String,
    pub kind: String,
    pub label: String,
}

/// Creates targets for every known repository and organization installation.
pub async fn sync_github_targets(pool: &SqlitePool) -> Result<(), FleetError> {
    let repositories = sqlx::query("SELECT id,installation_id FROM repositories")
        .fetch_all(pool)
        .await?;
    for row in repositories {
        ensure_target(
            pool,
            &CiTarget::GithubRepository {
                installation_id: external(row.get("installation_id"))?,
                repository_id: external(row.get("id"))?,
            },
        )
        .await?;
    }
    let organizations =
        sqlx::query("SELECT id,account_id FROM installations WHERE account_type='Organization'")
            .fetch_all(pool)
            .await?;
    for row in organizations {
        ensure_target(
            pool,
            &CiTarget::GithubOrganization {
                installation_id: external(row.get("id"))?,
                organization_id: external(row.get("account_id"))?,
            },
        )
        .await?;
    }
    Ok(())
}

/// Creates the fleet target of every GitLab connection (#139 D6): its own
/// project or group, from `scope_kind` and `scope_id`.
pub async fn sync_gitlab_targets(pool: &SqlitePool) -> Result<(), FleetError> {
    let connections = sqlx::query("SELECT id FROM gitlab_connections")
        .fetch_all(pool)
        .await?;
    for row in connections {
        let connection: String = row.get("id");
        gitlab_connection_target(pool, &connection).await?;
    }
    Ok(())
}

/// The fleet target of GitLab connection `connection_id` (its own project or
/// group), created on first use; `None` when the connection does not exist
/// or its target is retired (#183: a retired target is never revived).
pub async fn gitlab_connection_target(
    pool: &SqlitePool,
    connection_id: &str,
) -> Result<Option<String>, FleetError> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT scope_kind,scope_id FROM gitlab_connections WHERE id=?")
            .bind(connection_id)
            .fetch_optional(pool)
            .await?;
    let Some((scope_kind, scope_id)) = row else {
        return Ok(None);
    };
    let connection_id = super::domain::GitlabConnectionId::new(connection_id)
        .map_err(|_| FleetError::InvalidRequest("GitLab connection"))?;
    let scope_id = external(scope_id)?;
    let target = match scope_kind.as_str() {
        "project" => CiTarget::GitlabProject {
            connection_id,
            project_id: scope_id,
        },
        "group" => CiTarget::GitlabGroup {
            connection_id,
            group_id: scope_id,
        },
        _ => return Err(FleetError::InvalidRequest("GitLab scope kind")),
    };
    ensure_live_target(pool, &target).await
}

/// The fleet target ID for `target`, created on first use. GitHub and GitLab
/// targets are stored; Bitbucket targets are refused. A retired target is
/// never revived: its key answers `NotFound` (#183).
pub async fn ensure_target(pool: &SqlitePool, target: &CiTarget) -> Result<String, FleetError> {
    ensure_live_target(pool, target)
        .await?
        .ok_or(FleetError::NotFound)
}

/// [`ensure_target`], with `None` when `target`'s key belongs to a retired
/// row. The insert does nothing on a taken key, so a retired row is never
/// replaced either.
async fn ensure_live_target(
    pool: &SqlitePool,
    target: &CiTarget,
) -> Result<Option<String>, FleetError> {
    let key = target.canonical_key();
    let (kind, installation, repository, organization) = match target {
        CiTarget::GitlabProject {
            connection_id,
            project_id,
        } => {
            let project = i64::try_from(project_id.get())
                .map_err(|_| FleetError::InvalidRequest("project"))?;
            return ensure_gitlab_target(
                pool,
                &key,
                "gitlab_project",
                connection_id.as_str(),
                Some(project),
                None,
            )
            .await;
        }
        CiTarget::GitlabGroup {
            connection_id,
            group_id,
        } => {
            let group =
                i64::try_from(group_id.get()).map_err(|_| FleetError::InvalidRequest("group"))?;
            return ensure_gitlab_target(
                pool,
                &key,
                "gitlab_group",
                connection_id.as_str(),
                None,
                Some(group),
            )
            .await;
        }
        CiTarget::GithubRepository {
            installation_id,
            repository_id,
        } => (
            "github_repository",
            installation_id.get(),
            Some(repository_id.get()),
            None,
        ),
        CiTarget::GithubOrganization {
            installation_id,
            organization_id,
        } => (
            "github_organization",
            installation_id.get(),
            None,
            Some(organization_id.get()),
        ),
        _ => return Err(FleetError::InvalidRequest("only GitHub targets are synced")),
    };
    sqlx::query(
        "INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id,organization_id)
         VALUES (?,?,?,?,?,?) ON CONFLICT(canonical_key) DO NOTHING",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(kind)
    .bind(&key)
    .bind(i64::try_from(installation).map_err(|_| FleetError::InvalidRequest("installation"))?)
    .bind(repository.map(i64::try_from).transpose().map_err(|_| FleetError::InvalidRequest("repository"))?)
    .bind(organization.map(i64::try_from).transpose().map_err(|_| FleetError::InvalidRequest("organization"))?)
    .execute(pool)
    .await?;
    target_id_for_key(pool, &key).await
}

/// Inserts a `gitlab_project` or `gitlab_group` row once; every GitHub and
/// Bitbucket column stays NULL, as the 0047 shape CHECK requires.
async fn ensure_gitlab_target(
    pool: &SqlitePool,
    key: &str,
    kind: &'static str,
    connection_id: &str,
    project_id: Option<i64>,
    group_id: Option<i64>,
) -> Result<Option<String>, FleetError> {
    sqlx::query(
        "INSERT INTO fleet_ci_targets (id,kind,canonical_key,gitlab_connection_id,gitlab_project_id,gitlab_group_id)
         VALUES (?,?,?,?,?,?) ON CONFLICT(canonical_key) DO NOTHING",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(kind)
    .bind(key)
    .bind(connection_id)
    .bind(project_id)
    .bind(group_id)
    .execute(pool)
    .await?;
    target_id_for_key(pool, key).await
}

/// The unretired target with canonical key `key`.
async fn target_id_for_key(pool: &SqlitePool, key: &str) -> Result<Option<String>, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM fleet_ci_targets WHERE canonical_key=? AND retired_at IS NULL",
    )
    .bind(key)
    .fetch_optional(pool)
    .await?)
}

/// Unretired targets with a readable label, for granting hosts.
pub async fn list_targets(pool: &SqlitePool) -> Result<Vec<TargetSummary>, FleetError> {
    sync_github_targets(pool).await?;
    sync_gitlab_targets(pool).await?;
    let rows = sqlx::query(
        "SELECT t.id,t.kind,COALESCE(r.full_name,i.account_login,t.canonical_key) AS label
           FROM fleet_ci_targets t
           LEFT JOIN repositories r ON r.id=t.repository_id
           LEFT JOIN installations i ON i.id=t.installation_id AND t.kind='github_organization'
          WHERE t.retired_at IS NULL
          ORDER BY label",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| TargetSummary {
            id: row.get("id"),
            kind: row.get("kind"),
            label: row.get("label"),
        })
        .collect())
}

/// Where a pool with a profile runs its runners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Only on fleet machines.
    #[default]
    Machines,
    /// On a fleet machine when one can take the runner, else the built-in host.
    MachinesFirst,
    /// Wherever there's room: the built-in host when it can start the runner
    /// (fastest), else a ready fleet machine, else wait and try again.
    HostFirst,
}

impl Placement {
    const fn name(self) -> &'static str {
        match self {
            Self::Machines => "machines",
            Self::MachinesFirst => "machines_first",
            Self::HostFirst => "host_first",
        }
    }
}

/// The editable part of a pool's execution profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileInput {
    pub enabled: bool,
    pub runtime_kind: super::RuntimeKind,
    pub execution_os: super::ExecutionOs,
    pub architecture: super::Architecture,
    pub mode: super::protocol::agent::RunnerMode,
    pub image: String,
    pub labels: Vec<String>,
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub disk_bytes: u64,
    #[serde(default)]
    pub requires_docker_socket: bool,
    #[serde(default)]
    pub placement: Placement,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub revision: i64,
    #[serde(flatten)]
    pub input: ProfileInput,
    pub target_ids: Vec<String>,
    /// The machines this profile is pinned to; empty when it may run on any
    /// approved machine.
    pub host_ids: Vec<String>,
}

/// One platform a pool runs on: how and where each runner is isolated.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlatformInput {
    /// The platform's profile, when it already exists.
    #[serde(default)]
    pub id: Option<String>,
    pub runtime_kind: super::RuntimeKind,
    pub execution_os: super::ExecutionOs,
    pub architecture: super::Architecture,
    /// Left empty, a Docker platform gets the pool's own Docker image.
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub requires_docker_socket: bool,
}

/// A pool's fleet settings: what all its platforms share, and the platforms.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetSettingsInput {
    pub enabled: bool,
    #[serde(default)]
    pub placement: Placement,
    pub mode: super::protocol::agent::RunnerMode,
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub disk_bytes: u64,
    pub platforms: Vec<PlatformInput>,
    /// The machines the pool may run on. Left out, the pool keeps the
    /// machines it has; empty, it runs on any machine approved for its
    /// repositories; otherwise only on these machines (and still only where
    /// they are approved for its repositories and have room).
    #[serde(default)]
    pub host_ids: Option<Vec<String>>,
    /// Whether the pool's runners skip the catch-all `self-hosted-linux` /
    /// `self-hosted-macos` label, so only jobs asking for one of the pool's
    /// own labels run on them (#134). Left out, the pool keeps its setting
    /// (off for a new pool). Applies to runners started after the save.
    #[serde(default)]
    pub exclusive_labels: Option<bool>,
    /// Whether the pool's Docker runners keep `/tmp` in memory, up to
    /// `in_memory_tmp_mib` of their own memory limit (#394). Left out, the
    /// pool keeps its setting (off for a new pool). Refused when the pool's
    /// memory has no room for it. Applies to runners placed after the save.
    #[serde(default)]
    pub in_memory_tmp: Option<bool>,
    /// The size of that `/tmp` in MiB (#502). Left out, the pool keeps its
    /// size ([`DEFAULT_IN_MEMORY_TMP_MIB`] when it never set one). Zero is
    /// always refused, more than half of the pool's memory only while
    /// `/tmp` is in memory. Applies to runners placed after the save.
    #[serde(default)]
    pub in_memory_tmp_mib: Option<u32>,
    /// Whether the pool's waiting runners get a place that comes free on a
    /// machine before those of the other pools there (#461). Left out, the
    /// pool keeps its setting (off for a new pool). Applies at once, also to
    /// runners that wait already.
    #[serde(default)]
    pub first_on_shared_machines: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Platform {
    pub id: String,
    pub revision: i64,
    pub runtime_kind: super::RuntimeKind,
    pub execution_os: super::ExecutionOs,
    pub architecture: super::Architecture,
    pub image: String,
    pub requires_docker_socket: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetSettings {
    pub enabled: bool,
    pub placement: Placement,
    pub mode: super::protocol::agent::RunnerMode,
    pub cpu_millis: u32,
    pub memory_mib: u32,
    pub disk_bytes: u64,
    pub platforms: Vec<Platform>,
    pub target_ids: Vec<String>,
    /// The machines the pool is pinned to; empty when it may run on any
    /// approved machine.
    pub host_ids: Vec<String>,
    /// Whether the pool's runners skip the catch-all `self-hosted-linux` /
    /// `self-hosted-macos` label.
    pub exclusive_labels: bool,
    /// Whether the pool's Docker runners keep `/tmp` in memory.
    pub in_memory_tmp: bool,
    /// The size in MiB that `/tmp` has, or would have when turned on.
    pub in_memory_tmp_mib: u64,
    /// Whether the pool's waiting runners come first on the machines it
    /// shares with other pools.
    pub first_on_shared_machines: bool,
}

/// The pool's current (not archived) profiles, oldest first.
pub async fn pool_profiles(pool: &SqlitePool, pool_id: &str) -> Result<Vec<Profile>, FleetError> {
    let rows = sqlx::query(
        "SELECT id,revision,enabled,runtime_kind,execution_os,architecture,mode,image,labels_json,
                cpu_millis,memory_mib,disk_bytes,requires_docker_socket,placement
           FROM pool_execution_profiles WHERE pool_id=? AND archived_at IS NULL
          ORDER BY created_at,rowid",
    )
    .bind(pool_id)
    .fetch_all(pool)
    .await?;
    let mut profiles = Vec::with_capacity(rows.len());
    for row in rows {
        let id: String = row.get("id");
        let target_ids = sqlx::query_scalar(
            "SELECT target_id FROM profile_ci_targets WHERE profile_id=? AND enabled=1 AND revoked_at IS NULL",
        )
        .bind(&id)
        .fetch_all(pool)
        .await?;
        let host_ids = profile_host_ids(pool, &id).await?;
        let input = serde_json::from_value(serde_json::json!({
            "enabled": row.get::<bool, _>("enabled"),
            "runtimeKind": row.get::<String, _>("runtime_kind"),
            "executionOs": row.get::<String, _>("execution_os"),
            "architecture": row.get::<String, _>("architecture"),
            "mode": row.get::<String, _>("mode"),
            "image": row.get::<String, _>("image"),
            "labels": serde_json::from_str::<Vec<String>>(row.get("labels_json")).unwrap_or_default(),
            "cpuMillis": row.get::<i64, _>("cpu_millis"),
            "memoryMib": row.get::<i64, _>("memory_mib"),
            "diskBytes": row.get::<i64, _>("disk_bytes"),
            "requiresDockerSocket": row.get::<bool, _>("requires_docker_socket"),
            "placement": row.get::<String, _>("placement"),
        }))
        .map_err(|_| FleetError::Invariant("stored profile"))?;
        profiles.push(Profile {
            id,
            revision: row.get("revision"),
            input,
            target_ids,
            host_ids,
        });
    }
    Ok(profiles)
}

/// The pool's fleet settings, if it has any platform.
pub async fn pool_fleet(
    pool: &SqlitePool,
    pool_id: &str,
) -> Result<Option<FleetSettings>, FleetError> {
    let profiles = pool_profiles(pool, pool_id).await?;
    let Some(first) = profiles.first() else {
        return Ok(None);
    };
    let shared = first.input.clone();
    let mut target_ids = first.target_ids.clone();
    target_ids.sort();
    let host_ids = first.host_ids.clone();
    let exclusive_labels: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runner_pool_exclusive_labels WHERE pool_id=?)",
    )
    .bind(pool_id)
    .fetch_one(pool)
    .await?;
    Ok(Some(FleetSettings {
        enabled: profiles.iter().any(|profile| profile.input.enabled),
        placement: shared.placement,
        mode: shared.mode,
        cpu_millis: shared.cpu_millis,
        memory_mib: shared.memory_mib,
        disk_bytes: shared.disk_bytes,
        platforms: profiles
            .into_iter()
            .map(|profile| Platform {
                id: profile.id,
                revision: profile.revision,
                runtime_kind: profile.input.runtime_kind,
                execution_os: profile.input.execution_os,
                architecture: profile.input.architecture,
                image: profile.input.image,
                requires_docker_socket: profile.input.requires_docker_socket,
            })
            .collect(),
        target_ids,
        host_ids,
        exclusive_labels,
        in_memory_tmp: pool_in_memory_tmp(pool, pool_id).await?,
        in_memory_tmp_mib: pool_in_memory_tmp_mib(pool, pool_id).await?,
        first_on_shared_machines: pool_is_first(pool, pool_id).await?,
    }))
}

/// Whether the pool is first on the machines it shares (#461).
async fn pool_is_first(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT ",
        crate::pool_is_first_on_shared_machines!("?")
    ))
    .bind(pool_id)
    .fetch_one(executor)
    .await?)
}

/// Whether the pool's current profiles keep a runner's `/tmp` in memory
/// (#394). Every save writes the same setting to all of them.
async fn pool_in_memory_tmp(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pool_execution_profiles
                         WHERE pool_id=? AND archived_at IS NULL
                           AND json_extract(config_json,'$.in_memory_tmp')=1)",
    )
    .bind(pool_id)
    .fetch_one(executor)
    .await?)
}

/// The size in MiB of the pool's in-memory `/tmp`, also while it is off (#502).
async fn pool_in_memory_tmp_mib(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<u64, FleetError> {
    let stored: Option<Option<i64>> =
        sqlx::query_scalar("SELECT in_memory_tmp_mib FROM runner_pools WHERE id=?")
            .bind(pool_id)
            .fetch_optional(executor)
            .await?;
    Ok(in_memory_tmp_mib(stored.flatten()))
}

/// The size a pool's stored `in_memory_tmp_mib` stands for: `NULL` is a pool
/// that never set one. The column holds no negative number; one would read as
/// zero, which never fits.
pub(super) fn in_memory_tmp_mib(stored: Option<i64>) -> u64 {
    stored.map_or(DEFAULT_IN_MEMORY_TMP_MIB, |mib| {
        u64::try_from(mib).unwrap_or(0)
    })
}

/// The machines a profile is pinned to, sorted; empty when it has no host
/// selector.
async fn profile_host_ids(pool: &SqlitePool, profile_id: &str) -> Result<Vec<String>, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT host_id FROM profile_host_selectors WHERE profile_id=? AND kind='host' ORDER BY host_id",
    )
    .bind(profile_id)
    .fetch_all(pool)
    .await?)
}

/// The most machines one pool can be pinned to.
const MAX_PINNED_HOSTS: usize = 64;

/// Checks the machines a save pins the pool to: each listed once, and each a
/// machine that exists and is not retired or deleted. Returns them sorted.
async fn pinned_hosts(pool: &SqlitePool, host_ids: &[String]) -> Result<Vec<String>, FleetError> {
    if host_ids.len() > MAX_PINNED_HOSTS {
        return Err(FleetError::InvalidRequest("too many machines"));
    }
    let mut pinned = host_ids
        .iter()
        .map(|id| id.trim().to_owned())
        .collect::<Vec<_>>();
    pinned.sort();
    if pinned.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(FleetError::InvalidRequest("a machine is listed twice"));
    }
    for host in &pinned {
        let known: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM fleet_hosts WHERE id=? AND deleted_at IS NULL AND retired_at IS NULL",
        )
        .bind(host)
        .fetch_optional(pool)
        .await?;
        if known.is_none() {
            return Err(FleetError::InvalidRequest("unknown machine"));
        }
    }
    Ok(pinned)
}

/// The image a Docker platform runs when the pool has no Docker image of its own.
const STOCK_DOCKER_IMAGE: &str = "ghcr.io/actions/actions-runner:latest";

/// The one place a Docker runner's image is chosen when the pool has none of
/// its own (#139 round-2 block 2, D147-1): a GitHub or Bitbucket pool gets the
/// stock runner image; a GitLab pool (one with
/// `runner_pool_gitlab_connections` rows) gets the pinned gitlab-runner image
/// (#147), since the stock image cannot run GitLab jobs. A non-empty
/// `pool_image` is used as given.
pub fn docker_runner_image(pool_image: &str, gitlab: bool) -> String {
    match pool_image.trim() {
        "" if gitlab => crate::provisioning::GITLAB_RUNNER_IMAGE.to_owned(),
        "" => STOCK_DOCKER_IMAGE.to_owned(),
        image => image.to_owned(),
    }
}

/// Whether the pool runs GitLab runners: it has a GitLab connection.
pub async fn is_gitlab_pool(pool: &SqlitePool, pool_id: &str) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM runner_pool_gitlab_connections WHERE pool_id=?)",
    )
    .bind(pool_id)
    .fetch_one(pool)
    .await?
        != 0)
}

/// The Docker image the pool's built-in runners use, so a Docker platform
/// saved without an image gets the same tools.
async fn pool_docker_image(pool: &SqlitePool, pool_id: &str) -> Result<String, FleetError> {
    let row: Option<(String, String, String)> =
        sqlx::query_as("SELECT provider,image,docker_image FROM runner_pools WHERE id=?")
            .bind(pool_id)
            .fetch_optional(pool)
            .await?;
    let image = row
        .map(|(provider, image, docker_image)| {
            if docker_image.is_empty() && provider == "docker" {
                image
            } else {
                docker_image
            }
        })
        .unwrap_or_default();
    Ok(docker_runner_image(
        &image,
        is_gitlab_pool(pool, pool_id).await?,
    ))
}

/// Why [`save_pool_fleet`] refuses a pool whose runners would keep `/tmp` in
/// memory without the memory for it (#394), and a size of zero (#502).
pub const NO_ROOM_FOR_IN_MEMORY_TMP: &str =
    "an in-memory /tmp takes at least 1 MiB and at most half of the runner's memory";

/// The pool's per-run setting and its modes (#420). A platform that is off or
/// archived starts no runner, so it doesn't count.
pub const PER_RUN_MODES: &str = "SELECT pool.per_run_runners,pool.mode='persistent',
       EXISTS (SELECT 1 FROM pool_execution_profiles platform
                WHERE platform.pool_id=pool.id AND platform.enabled=1
                  AND platform.archived_at IS NULL AND platform.mode='persistent')
  FROM runner_pools pool WHERE pool.id=?";

/// Reads [`PER_RUN_MODES`]; all off for a pool that doesn't exist. A save
/// reads it inside its own write transaction, so that no other save can change
/// what it judged.
pub async fn per_run_modes(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<PerRunModes, sqlx::Error> {
    let stored: Option<(bool, bool, bool)> = sqlx::query_as(PER_RUN_MODES)
        .bind(pool_id)
        .fetch_optional(executor)
        .await?;
    Ok(stored.map_or_else(
        PerRunModes::default,
        |(per_run, pool_persistent, platforms_persistent)| PerRunModes {
            per_run,
            pool_persistent,
            platforms_persistent,
        },
    ))
}

/// Saves the pool's fleet settings: updates the platforms that are kept,
/// adds new ones and archives the ones left out. A platform's revision only
/// moves when it actually changes, so runners already waiting for it stay
/// valid. Refused for a pool in `deleting`.
pub async fn save_pool_fleet(
    pool: &SqlitePool,
    pool_id: &str,
    input: &FleetSettingsInput,
) -> Result<FleetSettings, FleetError> {
    use super::{ExecutionOs, RuntimeKind};
    if input.cpu_millis == 0 || input.memory_mib == 0 {
        return Err(FleetError::InvalidRequest("platforms need CPU and memory"));
    }
    if input.platforms.len() > 12 {
        return Err(FleetError::InvalidRequest("too many platforms"));
    }
    if input.enabled && input.platforms.is_empty() {
        return Err(FleetError::InvalidRequest(
            "add a platform to run on machines",
        ));
    }
    let unset = |platform: &PlatformInput| {
        platform.runtime_kind == RuntimeKind::Docker && platform.image.trim().is_empty()
    };
    let mut platforms = input.platforms.clone();
    if platforms.iter().any(unset) {
        let image = pool_docker_image(pool, pool_id).await?;
        for platform in platforms.iter_mut().filter(|platform| unset(platform)) {
            platform.image.clone_from(&image);
        }
    }
    let mut seen = Vec::new();
    for platform in &platforms {
        let fits = match platform.runtime_kind {
            RuntimeKind::Docker => platform.execution_os == ExecutionOs::Linux,
            RuntimeKind::TartVm => platform.execution_os == ExecutionOs::Macos,
            RuntimeKind::NativeProcess => true,
        };
        if !fits {
            return Err(FleetError::InvalidRequest("runtime doesn't run that OS"));
        }
        if platform.image.trim().is_empty() {
            return Err(FleetError::InvalidRequest("platform needs an image"));
        }
        super::protocol::primitives::ImageReference::try_from(platform.image.trim().to_owned())
            .map_err(|_| FleetError::InvalidRequest("image reference"))?;
        let key = (
            name(platform.runtime_kind),
            serde_value(&platform.execution_os)?,
            serde_value(&platform.architecture)?,
        );
        if seen.contains(&key) {
            return Err(FleetError::InvalidRequest("a platform is listed twice"));
        }
        seen.push(key);
    }
    // Left out, the save keeps the machines the pool is pinned to, so a client
    // that does not know about pinning (the web form) cannot clear it.
    let pins = match &input.host_ids {
        Some(host_ids) => pinned_hosts(pool, host_ids).await?,
        None => match pool_profiles(pool, pool_id).await?.first() {
            Some(profile) => profile.host_ids.clone(),
            None => Vec::new(),
        },
    };
    sync_github_targets(pool).await?;
    sync_gitlab_targets(pool).await?;
    let targets = pool_targets(pool, pool_id).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let deleting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state='deleting')",
    )
    .bind(pool_id)
    .fetch_one(&mut *tx)
    .await?;
    if deleting {
        return Err(FleetError::PoolDeleting);
    }
    let modes = per_run_modes(&mut *tx, pool_id).await?;
    validate_per_run_mode(
        modes,
        PerRunModes {
            platforms_persistent: input.enabled && input.mode == RunnerMode::Persistent,
            ..modes
        },
    )
    .map_err(FleetError::InvalidRequest)?;
    let now = crate::now_millis();
    let existing: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM pool_execution_profiles WHERE pool_id=? AND archived_at IS NULL",
    )
    .bind(pool_id)
    .fetch_all(&mut *tx)
    .await?;
    let in_memory_tmp = match input.in_memory_tmp {
        Some(in_memory_tmp) => in_memory_tmp,
        None => pool_in_memory_tmp(&mut *tx, pool_id).await?,
    };
    let stored_tmp_mib = pool_in_memory_tmp_mib(&mut *tx, pool_id).await?;
    let tmp_mib = input.in_memory_tmp_mib.map_or(stored_tmp_mib, u64::from);
    if tmp_mib == 0 || (in_memory_tmp && !in_memory_tmp_fits(tmp_mib, u64::from(input.memory_mib)))
    {
        return Err(FleetError::InvalidRequest(NO_ROOM_FOR_IN_MEMORY_TMP));
    }
    // The size is the pool's, but a queued runner is asked for again with the
    // new one only when its platform's revision moves.
    let tmp_resized = tmp_mib != stored_tmp_mib;
    if let Some(mib) = input.in_memory_tmp_mib {
        sqlx::query("UPDATE runner_pools SET in_memory_tmp_mib=? WHERE id=?")
            .bind(mib)
            .bind(pool_id)
            .execute(&mut *tx)
            .await?;
    }
    let first = match input.first_on_shared_machines {
        Some(first) => first,
        None => pool_is_first(&mut *tx, pool_id).await?,
    };
    // Set with the pool's counts; a platform this save adds takes it over.
    let automatic = super::limits::is_automatic(&mut *tx, pool_id).await?;
    let mode = serde_value(&input.mode)?;
    let disk = i64::try_from(input.disk_bytes).map_err(|_| FleetError::InvalidRequest("disk"))?;
    let mut kept = Vec::new();
    for platform in &platforms {
        let os = serde_value(&platform.execution_os)?;
        let architecture = serde_value(&platform.architecture)?;
        let docker_socket =
            platform.requires_docker_socket && platform.runtime_kind == RuntimeKind::Docker;
        let id = if let Some(id) = platform.id.as_ref().filter(|id| existing.contains(id)) {
            sqlx::query(
                "UPDATE pool_execution_profiles SET
                   revision=revision+1,enabled=?,runtime_kind=?,execution_os=?,architecture=?,mode=?,
                   requires_docker_socket=?,all_authorized_hosts=1,image=?,labels_json='[]',
                   cpu_millis=?,memory_mib=?,disk_bytes=?,placement=?,updated_at=?,
                   config_json=CASE WHEN ? THEN json_set(config_json,'$.in_memory_tmp',json('true'))
                                    ELSE json_remove(config_json,'$.in_memory_tmp') END
                 WHERE id=? AND NOT (enabled IS ? AND runtime_kind IS ? AND execution_os IS ?
                   AND architecture IS ? AND mode IS ? AND requires_docker_socket IS ? AND image IS ?
                   AND cpu_millis IS ? AND memory_mib IS ? AND disk_bytes IS ? AND placement IS ?
                   AND COALESCE(json_extract(config_json,'$.in_memory_tmp'),0) IS ? AND NOT ?)",
            )
            .bind(input.enabled)
            .bind(name(platform.runtime_kind))
            .bind(&os)
            .bind(&architecture)
            .bind(&mode)
            .bind(docker_socket)
            .bind(platform.image.trim())
            .bind(i64::from(input.cpu_millis))
            .bind(i64::from(input.memory_mib))
            .bind(disk)
            .bind(input.placement.name())
            .bind(now)
            .bind(in_memory_tmp)
            .bind(id)
            .bind(input.enabled)
            .bind(name(platform.runtime_kind))
            .bind(&os)
            .bind(&architecture)
            .bind(&mode)
            .bind(docker_socket)
            .bind(platform.image.trim())
            .bind(i64::from(input.cpu_millis))
            .bind(i64::from(input.memory_mib))
            .bind(disk)
            .bind(input.placement.name())
            .bind(in_memory_tmp)
            .bind(tmp_resized)
            .execute(&mut *tx)
            .await?;
            id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO pool_execution_profiles
                 (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                  requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,
                  disk_bytes,placement,created_at,updated_at,config_json)
                 VALUES (?,?,?,1,?,?,?,?,?,?,1,?,'[]',?,?,?,?,?,?,
                         CASE WHEN ? THEN json_object('in_memory_tmp',json('true')) ELSE '{}' END)",
            )
            .bind(&id)
            .bind(pool_id)
            .bind(format!("{os}-{architecture}-{}", name(platform.runtime_kind)))
            .bind(input.enabled)
            .bind(name(platform.runtime_kind))
            .bind(&os)
            .bind(&architecture)
            .bind(&mode)
            .bind(docker_socket)
            .bind(platform.image.trim())
            .bind(i64::from(input.cpu_millis))
            .bind(i64::from(input.memory_mib))
            .bind(disk)
            .bind(input.placement.name())
            .bind(now)
            .bind(now)
            .bind(in_memory_tmp)
            .execute(&mut *tx)
            .await?;
            id
        };
        sqlx::query("UPDATE profile_ci_targets SET enabled=0 WHERE profile_id=?")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        for target in &targets {
            // A retired target is never re-linked (#183).
            sqlx::query(
                "INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
                 SELECT ?,id,1 FROM fleet_ci_targets WHERE id=? AND retired_at IS NULL
                 ON CONFLICT(profile_id,target_id) DO UPDATE SET enabled=1,revoked_at=NULL",
            )
            .bind(&id)
            .bind(target)
            .execute(&mut *tx)
            .await?;
        }
        // Every platform of the pool carries the same pins: placement checks
        // them per profile (admission's host selector match).
        sqlx::query("DELETE FROM profile_host_selectors WHERE profile_id=? AND kind='host'")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        for host in &pins {
            sqlx::query(
                "INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES (?,'host',?)",
            )
            .bind(&id)
            .bind(host)
            .execute(&mut *tx)
            .await?;
        }
        kept.push(id);
    }
    for id in existing.iter().filter(|id| !kept.contains(id)) {
        sqlx::query(
            "UPDATE pool_execution_profiles SET enabled=0,archived_at=?,revision=revision+1,updated_at=?
             WHERE id=?",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    // Apart from the platforms above, and without a new revision: it changes no
    // runner, and the requests that wait name the revision they were made for.
    sqlx::query(
        "UPDATE pool_execution_profiles SET updated_at=?1,
           config_json=CASE WHEN ?2 THEN json_set(config_json,'$.first_on_shared_machines',json('true'))
                            ELSE json_remove(config_json,'$.first_on_shared_machines') END
         WHERE pool_id=?3 AND archived_at IS NULL
           AND COALESCE(json_extract(config_json,'$.first_on_shared_machines'),0) IS NOT ?2",
    )
    .bind(now)
    .bind(first)
    .bind(pool_id)
    .execute(&mut *tx)
    .await?;
    super::limits::set_automatic(&mut tx, pool_id, automatic, now).await?;
    match input.exclusive_labels {
        Some(true) => {
            sqlx::query("INSERT OR IGNORE INTO runner_pool_exclusive_labels (pool_id) VALUES (?)")
                .bind(pool_id)
                .execute(&mut *tx)
                .await?;
        }
        Some(false) => {
            sqlx::query("DELETE FROM runner_pool_exclusive_labels WHERE pool_id=?")
                .bind(pool_id)
                .execute(&mut *tx)
                .await?;
        }
        None => {}
    }
    tx.commit().await?;
    pool_fleet(pool, pool_id)
        .await?
        .ok_or(FleetError::Invariant("saved fleet settings"))
}

/// Whether a runner on this platform satisfies every label a job asked for:
/// `self-hosted`, the platform's OS and architecture, and the pool's own
/// labels.
#[must_use]
pub fn platform_supports_labels(
    execution_os: super::ExecutionOs,
    architecture: super::Architecture,
    requested: &[String],
    configured: &[String],
    exclusive: bool,
) -> bool {
    let os = match execution_os {
        super::ExecutionOs::Linux => "linux",
        super::ExecutionOs::Macos => "macos",
        super::ExecutionOs::Windows => "windows",
    };
    let arch = match architecture {
        super::Architecture::X64 => "x64",
        super::Architecture::Arm64 => "arm64",
    };
    requested.iter().all(|label| {
        label.eq_ignore_ascii_case("self-hosted")
            || label.eq_ignore_ascii_case(os)
            || label.eq_ignore_ascii_case(arch)
            || (os == "linux"
                && !exclusive
                && label.eq_ignore_ascii_case(crate::LINUX_RUNNER_LABEL))
            || (!crate::is_runner_system_label(label)
                && (!exclusive || !crate::is_catch_all_label(label))
                && configured
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(label)))
    })
}

/// Whether placement `p` may still be on a machine: it hasn't finished, or
/// capacity is still charged to a host for it. The one list of finished
/// placement states every fleet liveness check shares.
macro_rules! live_placement {
    () => {
        "(p.state NOT IN ('stopped','cleaned','failed')
          OR EXISTS (SELECT 1 FROM capacity_allocations a
                     WHERE a.placement_id=p.id AND a.state<>'released'))"
    };
}

/// Whether one of the pool's fleet workloads may still be on a machine:
/// [`live_placement!`] for any placement of pool `?1`. A deletion asks this
/// in every batch, under the write lock, so it starts from the few placements
/// that have not finished and the few allocations still held, not from the
/// pool's whole history. The macro decides what is live; the ranges before it
/// only let the state index skip placements, so they may skip no state but the
/// macro's finished ones. A state added later counts as live.
const LIVE_WORKLOADS: &str = concat!(
    "SELECT EXISTS (
       SELECT 1 FROM workload_placements p CROSS JOIN workload_intents i ON i.id=p.intent_id
        WHERE (p.state<'cleaned' OR (p.state>'cleaned' AND p.state<'failed')
               OR (p.state>'failed' AND p.state<'stopped') OR p.state>'stopped')
          AND i.pool_id=?1
          AND ",
    live_placement!(),
    ")
    OR EXISTS (
       SELECT 1 FROM capacity_allocations a INDEXED BY capacity_allocations_held_idx
        CROSS JOIN workload_placements p ON p.id=a.placement_id
        CROSS JOIN workload_intents i ON i.id=p.intent_id
        WHERE a.state != 'released' AND i.pool_id=?1)"
);

/// The names of the pools with work on a target of GitLab connection `?1`
/// that may still be on a machine, or that is queued for one. An admitted
/// intent is history: its placement says whether it is still live.
const LIVE_CONNECTION_WORK: &str = concat!(
    "SELECT DISTINCT rp.name AS pool FROM (
       SELECT i.pool_id FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
        WHERE p.target_id IN (SELECT id FROM fleet_ci_targets WHERE gitlab_connection_id=?1)
          AND ",
    live_placement!(),
    "
       UNION
       SELECT pool_id FROM workload_intents
        WHERE status='queued'
          AND target_id IN (SELECT id FROM fleet_ci_targets WHERE gitlab_connection_id=?1)
     ) work JOIN runner_pools rp ON rp.id=work.pool_id
     ORDER BY lower(pool)"
);

/// The fleet event written for each target that retires.
pub const TARGET_RETIRED_EVENT: &str = "fleet.target.retired";

/// What retiring a GitLab connection's fleet targets did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetiredTargets {
    pub target_ids: Vec<String>,
    pub host_grants_revoked: u64,
    pub session_grants_revoked: u64,
    pub profile_links_revoked: u64,
}

/// The outcome of [`retire_gitlab_connection_targets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionTargetsRetirement {
    /// Every target of the connection is retired and its grants and platform
    /// links revoked; the connection no longer blocks its own delete.
    Retired(RetiredTargets),
    /// Nothing changed: work of these pools (by name) may still be on a
    /// machine or is queued for one, on a target of the connection.
    LiveWork(Vec<String>),
}

/// Retires every fleet target of GitLab connection `connection_id`, in the
/// caller's transaction, as removing the connection does (#183). Refuses,
/// changing nothing, while work on one of them may still be on a machine or is
/// queued. Otherwise each target is retired (`retired_at` set and its
/// connection dropped in one UPDATE, so the connection can be deleted), its
/// machine and session grants are revoked with their revision bumped, its
/// platform links are disabled and revoked, and one `fleet.target.retired`
/// event records it. The target row stays, so fleet history keeps its
/// references.
pub async fn retire_gitlab_connection_targets(
    conn: &mut SqliteConnection,
    connection_id: &str,
    actor_user_id: &str,
    now: i64,
) -> Result<ConnectionTargetsRetirement, FleetError> {
    let pools: Vec<String> = sqlx::query_scalar(LIVE_CONNECTION_WORK)
        .bind(connection_id)
        .fetch_all(&mut *conn)
        .await?;
    if !pools.is_empty() {
        return Ok(ConnectionTargetsRetirement::LiveWork(pools));
    }
    let target_ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM fleet_ci_targets WHERE gitlab_connection_id=? ORDER BY id",
    )
    .bind(connection_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut retired = RetiredTargets::default();
    for target_id in &target_ids {
        let host_grants = sqlx::query(
            "UPDATE host_target_grants SET revoked_at=?,revision=revision+1
              WHERE target_id=? AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(target_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        let session_grants = sqlx::query(
            "UPDATE host_session_target_grants SET revoked_at=?,revision=revision+1
              WHERE target_id=? AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(target_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        let profile_links = sqlx::query(
            "UPDATE profile_ci_targets SET enabled=0,revoked_at=?
              WHERE target_id=? AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(target_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        sqlx::query(
            "UPDATE fleet_ci_targets SET retired_at=?,gitlab_connection_id=NULL
              WHERE id=? AND retired_at IS NULL",
        )
        .bind(now)
        .bind(target_id)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "INSERT INTO fleet_events (id,target_id,actor_user_id,kind,detail_json,created_at)
             VALUES (?,?,?,?,?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(target_id)
        .bind(actor_user_id)
        .bind(TARGET_RETIRED_EVENT)
        .bind(
            serde_json::json!({
                "gitlabConnectionId": connection_id,
                "hostGrantsRevoked": host_grants,
                "sessionGrantsRevoked": session_grants,
                "profileLinksRevoked": profile_links,
            })
            .to_string(),
        )
        .bind(now)
        .execute(&mut *conn)
        .await?;
        retired.host_grants_revoked += host_grants;
        retired.session_grants_revoked += session_grants;
        retired.profile_links_revoked += profile_links;
    }
    retired.target_ids = target_ids;
    Ok(ConnectionTargetsRetirement::Retired(retired))
}

/// Whether a pool can be deleted, as [`mark_pool_deleting`] found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolDeletion {
    /// It is `deleting` and paused, and has no live workload.
    Marked,
    /// Nothing changed: a workload may still be on a machine.
    StillRunning,
    /// There is no such pool (any more).
    Gone,
}

/// Marks a pool `deleting` and paused, unless a workload may still be on a
/// machine. Both are decided under one write lock, and admission places
/// nothing for a pool in `deleting`, so no workload starts afterwards.
pub async fn mark_pool_deleting(
    pool: &SqlitePool,
    pool_id: &str,
) -> Result<PoolDeletion, FleetError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let marked = mark_deleting(&mut tx, pool_id).await?;
    tx.commit().await?;
    Ok(marked)
}

async fn mark_deleting(
    conn: &mut SqliteConnection,
    pool_id: &str,
) -> Result<PoolDeletion, FleetError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=?)")
        .bind(pool_id)
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(PoolDeletion::Gone);
    }
    if sqlx::query_scalar::<_, bool>(LIVE_WORKLOADS)
        .bind(pool_id)
        .fetch_one(&mut *conn)
        .await?
    {
        return Ok(PoolDeletion::StillRunning);
    }
    sqlx::query(
        "UPDATE runner_pools SET paused=1,state='deleting',updated_at=?
          WHERE id=? AND (paused=0 OR state!='deleting')",
    )
    .bind(now_millis())
    .bind(pool_id)
    .execute(conn)
    .await?;
    Ok(PoolDeletion::Marked)
}

/// How long a batch may have held the write lock and still start another
/// statement. A batch is normally done in a few milliseconds; this ends it
/// early when its pages have to come from a slow disk.
const MAX_LOCK_HOLD: Duration = Duration::from_millis(100);

/// The pool's next intents, a few at a time. Each has at most one placement,
/// so a batch reads the history of these few and never walks past what
/// earlier batches deleted.
macro_rules! next_intents {
    () => {
        "SELECT id FROM workload_intents WHERE pool_id=?1 ORDER BY kind,rowid LIMIT 50"
    };
}
macro_rules! next_placements {
    () => {
        concat!(
            "SELECT id FROM workload_placements WHERE intent_id IN (",
            next_intents!(),
            ")"
        )
    };
}
macro_rules! next_commands {
    () => {
        concat!(
            "SELECT id FROM host_commands WHERE placement_id IN (",
            next_placements!(),
            ")"
        )
    };
}
macro_rules! next_runners {
    () => {
        "SELECT id FROM runners WHERE pool_id=?1 ORDER BY status,rowid LIMIT 50"
    };
}
macro_rules! pool_profiles {
    () => {
        "SELECT id FROM pool_execution_profiles WHERE pool_id=?1"
    };
}
/// Deletes at most `?2` rows of a table.
macro_rules! delete_rows {
    ($table:literal, $($condition:tt)+) => {
        concat!(
            "DELETE FROM ", $table, " WHERE rowid IN (SELECT rowid FROM ", $table,
            " WHERE ", $($condition)+, " LIMIT ?2)"
        )
    };
}

/// What a pool's deletion removes, children before parents, binding
/// `(pool_id, rows)`. The statements of a step run in order, each until it
/// finds no more, and the step repeats until its last one, which deletes the
/// parents, finds none. What the pool row would cascade to or clear in bulk is
/// listed too, so that deleting the row itself has almost nothing left to do.
const DELETION_STEPS: [&[&str]; 9] = [
    &[
        delete_rows!(
            "host_command_attempts",
            "command_id IN (",
            next_commands!(),
            ")"
        ),
        delete_rows!(
            "host_command_results",
            "command_id IN (",
            next_commands!(),
            ")"
        ),
        delete_rows!(
            "host_commands",
            "placement_id IN (",
            next_placements!(),
            ")"
        ),
        delete_rows!("fleet_events", "placement_id IN (", next_placements!(), ")"),
        delete_rows!(
            "fleet_bootstrap_material",
            "placement_id IN (",
            next_placements!(),
            ")"
        ),
        delete_rows!(
            "capacity_allocations",
            "placement_id IN (",
            next_placements!(),
            ")"
        ),
        delete_rows!(
            "adoption_operations",
            "replacement_placement_id IN (",
            next_placements!(),
            ")"
        ),
        // A retried start names the placement it retries (0041), whose own
        // intent may be in another batch.
        concat!(
            "UPDATE workload_intents SET retry_of_placement_id=NULL WHERE rowid IN (
               SELECT rowid FROM workload_intents WHERE retry_of_placement_id IN (",
            next_placements!(),
            ") LIMIT ?2)"
        ),
        delete_rows!(
            "workload_placements",
            "intent_id IN (",
            next_intents!(),
            ")"
        ),
        delete_rows!("workload_intents", "id IN (", next_intents!(), ")"),
    ],
    &[delete_rows!(
        "adoption_operations",
        "profile_id IN (",
        pool_profiles!(),
        ")"
    )],
    &[delete_rows!(
        "profile_ci_targets",
        "profile_id IN (",
        pool_profiles!(),
        ")"
    )],
    &[delete_rows!(
        "profile_host_selectors",
        "profile_id IN (",
        pool_profiles!(),
        ")"
    )],
    &[delete_rows!("pool_execution_profiles", "pool_id=?1")],
    &[delete_rows!("runner_events", "pool_id=?1")],
    &[delete_rows!("capacity_samples", "pool_id=?1")],
    &["UPDATE gitlab_jobs SET pool_id=NULL WHERE rowid IN (
         SELECT rowid FROM gitlab_jobs WHERE pool_id=?1 LIMIT ?2)"],
    &[
        delete_rows!("runner_events", "runner_id IN (", next_runners!(), ")"),
        delete_rows!("runners", "id IN (", next_runners!(), ")"),
    ],
];

/// Deletes a pool along with its finished fleet history (platforms,
/// workloads, placements and their host commands), which would otherwise
/// keep the pool row alive, and its runners, events and samples. Returns
/// false while a workload may still be on a machine.
///
/// The history can be long, and every other writer waits at most
/// `busy_timeout` for the write lock (#402). So it goes in batches, each its
/// own transaction of at most [`BATCH_SIZE`] rows, with the lock left free
/// between them for as long as it was held. Each batch looks for a live
/// workload again before it deletes anything, and the pool stays `deleting`
/// until the last one, which removes its row. Dropping this future or an error
/// keeps what the batches before it deleted; calling again deletes the rest,
/// and two calls at once share the work.
pub async fn delete_pool(pool: &SqlitePool, pool_id: &str) -> Result<bool, FleetError> {
    loop {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let locked = Instant::now();
        match mark_deleting(&mut tx, pool_id).await? {
            PoolDeletion::Marked => {}
            PoolDeletion::StillRunning => return Ok(false),
            PoolDeletion::Gone => return Ok(true),
        }
        let finished = delete_pool_batch(&mut tx, pool_id, locked).await?;
        tx.commit().await?;
        if finished {
            return Ok(true);
        }
        tokio::time::sleep(BATCH_PAUSE.max(locked.elapsed())).await;
    }
}

/// Deletes the pool's next rows. Returns true once that included the pool's
/// own row; nothing can have been added since its last child was looked for,
/// because `conn` holds the write lock.
async fn delete_pool_batch(
    conn: &mut SqliteConnection,
    pool_id: &str,
    locked: Instant,
) -> Result<bool, FleetError> {
    let mut left = BATCH_SIZE;
    for step in DELETION_STEPS {
        loop {
            let mut rows = 0;
            for statement in step {
                rows = sqlx::query(*statement)
                    .bind(pool_id)
                    .bind(left)
                    .execute(&mut *conn)
                    .await?
                    .rows_affected();
                left -= i64::try_from(rows).unwrap_or(left);
                // Only a batch that deleted something may end early, or a
                // slow disk could keep one from ever getting anywhere.
                if left <= 0 || (left < BATCH_SIZE && locked.elapsed() >= MAX_LOCK_HOLD) {
                    return Ok(false);
                }
            }
            if rows == 0 {
                break;
            }
        }
    }
    sqlx::query("DELETE FROM runner_pools WHERE id=?")
        .bind(pool_id)
        .execute(conn)
        .await?;
    Ok(true)
}

/// The targets a pool serves: its repositories, or its organization.
/// Links a repository that joined the pool after its fleet settings were
/// saved to the pool's platforms, as saving them would. Without the link every
/// runner for it is refused. Machines still have to be approved for it.
pub async fn link_pool_target(
    pool: &SqlitePool,
    pool_id: &str,
    target_id: &str,
) -> Result<(), FleetError> {
    sqlx::query(
        "INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
         SELECT p.id,t.id,1 FROM pool_execution_profiles p
           JOIN runner_pools rp ON rp.id=p.pool_id
           JOIN fleet_ci_targets t ON t.id=?2
          WHERE p.pool_id=?1 AND p.archived_at IS NULL AND t.retired_at IS NULL
            AND ((t.kind='github_repository'
                  AND (rp.repository_id=t.repository_id OR EXISTS (
                    SELECT 1 FROM runner_pool_repositories pr
                     WHERE pr.pool_id=rp.id AND pr.repository_id=t.repository_id)))
              OR (t.kind IN ('gitlab_project','gitlab_group') AND EXISTS (
                    SELECT 1 FROM runner_pool_gitlab_connections rpc
                      JOIN gitlab_connections gc ON gc.id=rpc.connection_id
                     WHERE rpc.pool_id=rp.id AND gc.id=t.gitlab_connection_id
                       AND ((t.kind='gitlab_project' AND gc.scope_kind='project'
                             AND t.gitlab_project_id=gc.scope_id)
                         OR (t.kind='gitlab_group' AND gc.scope_kind='group'
                             AND t.gitlab_group_id=gc.scope_id)))))
         ON CONFLICT(profile_id,target_id) DO UPDATE SET enabled=1,revoked_at=NULL",
    )
    .bind(pool_id)
    .bind(target_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pool_targets(pool: &SqlitePool, pool_id: &str) -> Result<Vec<String>, FleetError> {
    let row = sqlx::query("SELECT scope,installation_id FROM runner_pools WHERE id=?")
        .bind(pool_id)
        .fetch_optional(pool)
        .await?
        .ok_or(FleetError::NotFound)?;
    // #139 D6: a GitLab pool's targets are its connections' own targets, in
    // membership order, and never the installation's GitHub targets.
    let connections: Vec<String> = sqlx::query_scalar(
        "SELECT connection_id FROM runner_pool_gitlab_connections WHERE pool_id=?
          ORDER BY created_at,connection_id",
    )
    .bind(pool_id)
    .fetch_all(pool)
    .await?;
    if !connections.is_empty() || row.get::<String, _>("scope") == "gitlab" {
        let mut targets = Vec::new();
        for connection in connections {
            if let Some(target) = gitlab_connection_target(pool, &connection).await? {
                targets.push(target);
            }
        }
        return Ok(targets);
    }
    if row.get::<String, _>("scope") == "repository" {
        let repositories = sqlx::query(
            "SELECT r.id,r.installation_id FROM runner_pool_repositories pr
               JOIN repositories r ON r.id=pr.repository_id WHERE pr.pool_id=?",
        )
        .bind(pool_id)
        .fetch_all(pool)
        .await?;
        let mut targets = Vec::new();
        for repository in repositories {
            targets.push(
                ensure_target(
                    pool,
                    &CiTarget::GithubRepository {
                        installation_id: external(repository.get("installation_id"))?,
                        repository_id: external(repository.get("id"))?,
                    },
                )
                .await?,
            );
        }
        return Ok(targets);
    }
    let installation_id: i64 = row.get("installation_id");
    let organization: Option<i64> =
        sqlx::query_scalar("SELECT account_id FROM installations WHERE id=?")
            .bind(installation_id)
            .fetch_optional(pool)
            .await?;
    let Some(organization) = organization else {
        return Ok(Vec::new());
    };
    Ok(vec![
        ensure_target(
            pool,
            &CiTarget::GithubOrganization {
                installation_id: external(installation_id)?,
                organization_id: external(organization)?,
            },
        )
        .await?,
    ])
}

fn external(value: i64) -> Result<ExternalId, FleetError> {
    u64::try_from(value)
        .ok()
        .and_then(|value| ExternalId::new(value).ok())
        .ok_or(FleetError::InvalidRequest("external ID"))
}

const fn name(kind: super::RuntimeKind) -> &'static str {
    match kind {
        super::RuntimeKind::Docker => "docker",
        super::RuntimeKind::TartVm => "tart_vm",
        super::RuntimeKind::NativeProcess => "native_process",
    }
}

fn serde_value<T: Serialize>(value: &T) -> Result<String, FleetError> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(value)) => Ok(value),
        _ => Err(FleetError::Invariant("enum value")),
    }
}

/// A runner waiting for a fleet machine, with the reason admission recorded.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedRunner {
    pub runner_id: String,
    pub runner_name: Option<String>,
    pub reason: Option<String>,
    pub queued_at: i64,
}

/// The pool's runners still waiting for a machine, oldest first.
pub async fn pool_queue(pool: &SqlitePool, pool_id: &str) -> Result<Vec<QueuedRunner>, FleetError> {
    let rows = sqlx::query(
        "SELECT i.workload_id,r.name,i.reason_code,i.created_at FROM workload_intents i
           LEFT JOIN runners r ON r.id=i.workload_id
          WHERE i.pool_id=? AND i.status='queued' ORDER BY i.created_at LIMIT 50",
    )
    .bind(pool_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| QueuedRunner {
            runner_id: row.get("workload_id"),
            runner_name: row.get("name"),
            reason: row.get("reason_code"),
            queued_at: row.get("created_at"),
        })
        .collect())
}

/// A machine that could run this pool's work but takes none while some of
/// its placements are unconfirmed.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedHost {
    pub host_id: String,
    pub name: String,
    pub unconfirmed: i64,
    /// When its oldest unconfirmed placement became unconfirmed.
    pub since: i64,
}

/// The pool's machines held back by unconfirmed placements.
pub async fn pool_blocked_hosts(
    pool: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<BlockedHost>, FleetError> {
    let rows = sqlx::query(
        "SELECT h.id,h.name,COUNT(*) AS unconfirmed,MIN(w.updated_at) AS since
           FROM fleet_hosts h JOIN workload_placements w ON w.host_id=h.id AND w.state='uncertain'
          WHERE h.lifecycle_state IN ('active','draining') AND EXISTS (
            SELECT 1 FROM pool_execution_profiles p
              JOIN host_backends b ON b.host_id=h.id AND b.runtime_kind=p.runtime_kind
                                  AND b.execution_os=p.execution_os AND b.architecture=p.architecture
                                  AND b.enabled=1
              JOIN profile_ci_targets pt ON pt.profile_id=p.id AND pt.enabled=1 AND pt.revoked_at IS NULL
              JOIN host_target_grants g ON g.host_id=h.id AND g.target_id=pt.target_id
                                       AND g.allow_schedule=1 AND g.revoked_at IS NULL
             WHERE p.pool_id=? AND p.enabled=1 AND p.archived_at IS NULL)
          GROUP BY h.id ORDER BY since",
    )
    .bind(pool_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| BlockedHost {
            host_id: row.get("id"),
            name: row.get("name"),
            unconfirmed: row.get("unconfirmed"),
            since: row.get("since"),
        })
        .collect())
}

/// SQL: `fleet_hosts` row `$alias` may take new work (#316): no placement on
/// it, of any epoch, is `uncertain`. A machine keeps its work authority while
/// a placement on it is uncertain, so the cleanup that settles the placement
/// reaches its agent. Until the agent's proof settles it, the machine takes
/// no new runner. Every check that means "may take new work" applies this
/// one rule: admission, the scaler's machine checks, the start issue and
/// queue eligibility. The checks that only let a command resolve something
/// (delivery, output upload) use the authority alone. Binds nothing.
#[macro_export]
macro_rules! fleet_host_takes_new_work {
    ($alias:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM workload_placements uncertain_placement
              WHERE uncertain_placement.host_id=",
            $alias,
            ".id AND uncertain_placement.state='uncertain')"
        )
    };
}

/// SQL: `pool_execution_profiles` row `$profile` may run on the machine of
/// `host_backends` row `$backend`, by the profile's machine pin and tag
/// selectors. A profile with neither runs on no machine unless it is set to
/// run on every authorized one. Binds nothing.
#[macro_export]
macro_rules! fleet_profile_selects_host {
    ($profile:literal, $backend:literal) => {
        concat!(
            "((EXISTS (SELECT 1 FROM profile_host_selectors any_selector WHERE any_selector.profile_id=",
            $profile,
            ".id) OR ",
            $profile,
            ".all_authorized_hosts=1) AND (NOT EXISTS (SELECT 1 FROM profile_host_selectors hs WHERE hs.profile_id=",
            $profile,
            ".id AND hs.kind='host') OR EXISTS (SELECT 1 FROM profile_host_selectors hs WHERE hs.profile_id=",
            $profile,
            ".id AND hs.kind='host' AND hs.host_id=",
            $backend,
            ".host_id)) AND NOT EXISTS (SELECT 1 FROM profile_host_selectors ts WHERE ts.profile_id=",
            $profile,
            ".id AND ts.kind='tag' AND NOT EXISTS (SELECT 1 FROM json_each((SELECT tags_json FROM fleet_hosts WHERE id=",
            $backend,
            ".host_id)) WHERE json_each.key=ts.tag_key AND json_each.value=ts.tag_value)))"
        )
    };
}

/// The queue timeout in milliseconds, ten minutes, as a literal for SQL; see
/// [`QUEUE_TIMEOUT_MILLIS`].
#[macro_export]
macro_rules! queue_timeout_millis {
    () => {
        600_000
    };
}

/// How long a start that no machine takes is waited for. A start request older
/// than this is given up, and a machine that has said nothing for this long can
/// no longer be asked about its runners (#422), so one there for a run no longer
/// counts as on the way for it (#409).
pub const QUEUE_TIMEOUT_MILLIS: i64 = crate::queue_timeout_millis!();

/// SQL: each backend, with its host and resource domain, that an active,
/// online machine offers for the platform whose id is `$profile`, with the
/// right grants, no pressure, live work authority and nothing uncertain on it
/// ([`fleet_host_takes_new_work!`]). `$profile` is a bind (`"?"`) or an outer
/// query's profile id column. Binds what `$profile` binds, then the heartbeat
/// cutoff and now.
#[macro_export]
macro_rules! fleet_authorized_backends {
    ($profile:literal) => {
        concat!(
            "SELECT b.host_id,b.domain_id FROM pool_execution_profiles p
            JOIN host_backends b ON b.runtime_kind=p.runtime_kind AND b.execution_os=p.execution_os
                                AND b.architecture=p.architecture AND b.enabled=1 AND b.readiness='ready'
            JOIN fleet_hosts h ON h.id=b.host_id
            JOIN profile_ci_targets pt ON pt.profile_id=p.id AND pt.enabled=1 AND pt.revoked_at IS NULL
            JOIN host_target_grants g ON g.host_id=h.id AND g.target_id=pt.target_id
                                     AND g.allow_schedule=1 AND g.revoked_at IS NULL
           WHERE p.id=",
            $profile,
            " AND h.enrollment_state='approved' AND h.lifecycle_state='active'
             AND h.integrity_state='verified' AND h.pressure_state='normal'
             AND h.last_heartbeat_at>? AND h.authority_expires_at>? AND ",
            $crate::fleet_host_takes_new_work!("h"),
            " AND (p.runtime_kind!='native_process' OR g.allow_native=1)"
        )
    };
}

/// SQL: the fleet platform whose id is `$profile` (an outer query's profile
/// id column) can take new work now: some machine its profile selects
/// ([`fleet_profile_selects_host!`]) offers it a
/// [`fleet_authorized_backends!`] backend. Queue ownership splices this in,
/// so a pool none of whose machines can take a job passes the job on (#316).
/// Binds the heartbeat cutoff and now.
#[macro_export]
macro_rules! fleet_platform_eligible {
    ($profile:literal) => {
        concat!(
            "EXISTS (",
            $crate::fleet_authorized_backends!($profile),
            " AND ",
            $crate::fleet_profile_selects_host!("p", "b"),
            ")"
        )
    };
}

/// [`fleet_authorized_backends!`] for a profile bound first: binds the
/// profile, the heartbeat cutoff and now.
macro_rules! authorized_backends {
    () => {
        crate::fleet_authorized_backends!("?")
    };
}

/// Some machine offers an [`authorized_backends`] backend for the platform.
macro_rules! authorized_machine {
    () => {
        concat!("EXISTS (", authorized_backends!(), ")")
    };
}

/// Per (host, resource domain): what is not yet allocated of its CPU, memory and
/// disk, and the domain it is part of.
type Domains = (
    std::collections::HashMap<(String, String), [i64; 3]>,
    std::collections::HashMap<(String, String), Option<String>>,
);

/// The allocations still held: read from their own partial index (migration 0059),
/// since those already released are never deleted and only grow in number. Binds
/// nothing.
pub(crate) const HELD_BY_DOMAIN: &str =
    "SELECT host_id,domain_id,SUM(cpu_millis),SUM(memory_mib),SUM(disk_bytes)
   FROM capacity_allocations INDEXED BY capacity_allocations_held_idx
  WHERE state != 'released' GROUP BY host_id,domain_id";

/// The room, by pool, machine and domain, that placements hold whose runner has left
/// service, unless they are [`not_coming_back!`](crate::not_coming_back). It is read
/// from the same rows as [`HELD_BY_DOMAIN`], so room that has been given back is in
/// neither. Binds nothing.
const LEAVING: &str = concat!(
    "SELECT gone_intent.pool_id,held.host_id,held.domain_id,held.cpu_millis,held.memory_mib,held.disk_bytes
       FROM capacity_allocations held INDEXED BY capacity_allocations_held_idx
      CROSS JOIN workload_placements left_over ON left_over.id=held.placement_id
      CROSS JOIN workload_intents gone_intent ON gone_intent.id=left_over.intent_id
      CROSS JOIN fleet_hosts gone_host ON gone_host.id=left_over.host_id
       LEFT JOIN runners gone ON gone.id=left_over.workload_id
      WHERE held.state!='released' AND gone_intent.kind='ci_runner'
        AND (gone.id IS NULL OR NOT ",
    crate::runner_in_service!("gone"),
    ") AND NOT ",
    crate::not_coming_back!()
);

/// The resource domains, less what is allocated of them if `in_use`.
async fn load_domains(
    connection: &mut SqliteConnection,
    in_use: bool,
) -> Result<Domains, sqlx::Error> {
    let mut free = std::collections::HashMap::new();
    let mut parents = std::collections::HashMap::new();
    for (host, domain, parent, cpu, memory, disk) in
        sqlx::query_as::<_, (String, String, Option<String>, i64, i64, i64)>(
            "SELECT host_id,id,parent_domain_id,cpu_millis,memory_mib,disk_bytes
               FROM host_resource_domains",
        )
        .fetch_all(&mut *connection)
        .await?
    {
        let key = (host, domain);
        free.insert(key.clone(), [cpu, memory, disk]);
        parents.insert(key, parent);
    }
    if in_use {
        for (host, domain, cpu, memory, disk) in
            sqlx::query_as::<_, (String, String, i64, i64, i64)>(HELD_BY_DOMAIN)
                .fetch_all(&mut *connection)
                .await?
        {
            if let Some(free) = free.get_mut(&(host, domain)) {
                for (free, used) in free.iter_mut().zip([cpu, memory, disk]) {
                    *free -= used;
                }
            }
        }
    }
    Ok((free, parents))
}

/// Room left on fleet machines, counted in runners per platform. Platforms on
/// one machine draw on the same resource domains, as admission does.
#[derive(Clone)]
struct Room {
    /// Per (host, resource domain): CPU, memory and disk not yet allocated.
    free: std::collections::HashMap<(String, String), [i64; 3]>,
    parents: std::collections::HashMap<(String, String), Option<String>>,
    /// Per platform: the (host, domain) of each backend that could take it.
    backends: Vec<Vec<(String, String)>>,
    /// Per platform: what one runner reserves.
    request: Vec<[i64; 3]>,
}

impl Room {
    async fn load(pool: &SqlitePool, profiles: &[Profile]) -> Result<Self, FleetError> {
        let now = crate::now_millis();
        let mut backends = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let rows: Vec<(String, String)> = sqlx::query_as(concat!(
                "SELECT DISTINCT * FROM (",
                authorized_backends!(),
                ")"
            ))
            .bind(&profile.id)
            .bind(now - 45_000)
            .bind(now)
            .fetch_all(pool)
            .await?;
            backends.push(rows);
        }
        let mut connection = pool.acquire().await?;
        let (free, parents) = load_domains(&mut connection, true).await?;
        drop(connection);
        let request = profiles
            .iter()
            .map(|profile| {
                [
                    i64::from(profile.input.cpu_millis),
                    i64::from(profile.input.memory_mib),
                    i64::try_from(profile.input.disk_bytes).unwrap_or(i64::MAX),
                ]
            })
            .collect();
        Ok(Self {
            free,
            parents,
            backends,
            request,
        })
    }

    /// The domain and its ancestors, which a runner on it draws from.
    fn path(&self, (host, domain): &(String, String)) -> Vec<(String, String)> {
        let mut path = Vec::new();
        let mut next = Some(domain.clone());
        while let Some(domain) = next {
            let key = (host.clone(), domain);
            if path.contains(&key) {
                break;
            }
            next = self.parents.get(&key).cloned().flatten();
            path.push(key);
        }
        path
    }

    /// Runners of platform `index` that still fit on this backend.
    fn fits(&self, index: usize, backend: &(String, String)) -> i64 {
        let request = self.request[index];
        self.path(backend)
            .iter()
            .map(|domain| {
                let free = self.free.get(domain).copied().unwrap_or_default();
                (0..3)
                    .map(|axis| {
                        if request[axis] > 0 {
                            free[axis].max(0) / request[axis]
                        } else if free[axis] >= 0 {
                            i64::MAX
                        } else {
                            0
                        }
                    })
                    .min()
                    .unwrap_or(0)
            })
            .min()
            .unwrap_or(0)
    }

    /// Runners of platform `index` that still fit across its machines.
    fn slots(&self, index: usize) -> i64 {
        self.backends[index]
            .iter()
            .map(|backend| self.fits(index, backend))
            .fold(0, i64::saturating_add)
    }

    /// Takes one runner's room on the platform's roomiest machine, if any has room.
    fn take(&mut self, index: usize) {
        let Some(backend) = self.backends[index]
            .iter()
            .filter(|backend| self.fits(index, backend) > 0)
            .max_by_key(|backend| self.fits(index, backend))
            .cloned()
        else {
            return;
        };
        self.occupy(index, &backend);
    }

    /// Takes one runner's room of platform `index` on this backend.
    fn occupy(&mut self, index: usize, backend: &(String, String)) {
        let request = self.request[index];
        for domain in self.path(backend) {
            if let Some(free) = self.free.get_mut(&domain) {
                for axis in 0..3 {
                    free[axis] -= request[axis];
                }
            }
        }
    }

    /// Takes room for up to `limit` runners, each where a platform has the most places on
    /// one machine, as the automatic maximum counts, and
    /// says for how many there was: platforms that share a machine share its room.
    fn fill(&mut self, limit: i64) -> i64 {
        let mut placed = 0;
        while placed < limit {
            let room = &*self;
            let roomiest = (0..room.backends.len())
                .flat_map(|index| {
                    room.backends[index]
                        .iter()
                        .map(move |backend| (room.fits(index, backend), index, backend))
                })
                .max_by_key(|(fits, ..)| *fits)
                .filter(|(fits, ..)| *fits > 0);
            let Some((_, index, backend)) = roomiest else {
                break;
            };
            let backend = backend.clone();
            self.occupy(index, &backend);
            placed += 1;
        }
        placed
    }
}

/// How many jobs the machines of a pinned pool can serve now, whatever the pool's
/// maximum (#400); see [`pinned_rooms`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PinnedRoom {
    /// All its jobs together.
    pub(crate) all: i64,
    /// Jobs that ask for a runner of their own run. A runner started for one run is
    /// counted here too, though only that run's jobs can use it
    /// ([`PinnedMachines::started`]).
    pub(crate) for_runs: i64,
    /// The other jobs, which can't take the place of a runner started for a run.
    pub(crate) plain: i64,
}

/// A pool whose runners all go to machines it is pinned to.
struct PinnedPool {
    id: String,
    name: String,
    max_count: i64,
    platforms: Vec<PinnedPlatform>,
}

struct PinnedPlatform {
    profile: String,
    os: String,
    architecture: String,
    /// What one runner reserves.
    request: [i64; 3],
}

/// A runner of a pinned pool that has no job yet, on a machine that is heard from.
struct Jobless {
    os: String,
    architecture: String,
    /// It takes a job of a run, or makes way for a runner that does.
    for_a_run: bool,
    /// The run it was started for, whose jobs are the only ones it takes. `None` once it
    /// has had its job.
    started_for: Option<RunKey>,
}

/// A run and the label its jobs ask for, in lower case.
pub(crate) type RunKey = (i64, String);

/// A runner without a job that was started for a run: room for that run's jobs only.
#[derive(Clone, Debug)]
pub(crate) struct StartedFor {
    pub(crate) run: RunKey,
    /// Which of the pool's platforms it is one of.
    pub(crate) platforms: Vec<bool>,
}

/// What the machines of a pinned pool can serve now; see [`pinned_rooms`].
pub(crate) struct PinnedMachines {
    max_count: i64,
    platforms: Vec<PinnedPlatform>,
    room: Room,
    jobless: Vec<Jobless>,
}

/// Pool, runner, machine, the run it was started for and its label, whether GitHub
/// answers about it, whether it has had its only job, system and architecture.
type JoblessRow = (
    String,
    String,
    String,
    Option<i64>,
    String,
    bool,
    bool,
    String,
    String,
);

impl Jobless {
    fn is_one_of(&self, platform: &PinnedPlatform) -> bool {
        platform.os == self.os && platform.architecture == self.architecture
    }
}

impl PinnedMachines {
    /// Which of the pool's platforms run a job with `labels`, one of the pool's
    /// jobs: those with the system it names. `None` when that makes no difference.
    pub(crate) fn platforms_for(&self, labels: &[String]) -> Option<Vec<bool>> {
        let runs = |platform: &PinnedPlatform| {
            labels.iter().all(|label| {
                let label = label.to_ascii_lowercase();
                match label.as_str() {
                    crate::LINUX_RUNNER_LABEL => platform.os == "linux",
                    crate::MACOS_RUNNER_LABEL => platform.os == "macos",
                    "linux" | "macos" | "windows" => platform.os == label,
                    "x64" | "arm64" | "arm" | "x86" => platform.architecture == label,
                    _ => true,
                }
            })
        };
        let platforms: Vec<bool> = self.platforms.iter().map(runs).collect();
        (platforms.contains(&true) && platforms.contains(&false)).then_some(platforms)
    }

    /// The pool's runners without a job that were started for a run.
    pub(crate) fn started(&self) -> std::sync::Arc<[StartedFor]> {
        self.jobless
            .iter()
            .filter_map(|runner| {
                Some(StartedFor {
                    run: runner.started_for.clone()?,
                    platforms: self
                        .platforms
                        .iter()
                        .map(|platform| runner.is_one_of(platform))
                        .collect(),
                })
            })
            .collect()
    }

    /// The room for jobs that only `platforms` run, or for all the pool's.
    pub(crate) fn room(&self, platforms: Option<&[bool]>) -> PinnedRoom {
        let chosen = |index: usize| platforms.is_none_or(|platforms| platforms[index]);
        let mut room = self.room.clone();
        for (index, backends) in room.backends.iter_mut().enumerate() {
            if !chosen(index) {
                backends.clear();
            }
        }
        let new = room.fill(self.max_count);
        let mut jobs = PinnedRoom {
            all: new,
            for_runs: new,
            plain: new,
        };
        for runner in &self.jobless {
            let there = platforms.is_none()
                || self
                    .platforms
                    .iter()
                    .enumerate()
                    .any(|(index, platform)| chosen(index) && runner.is_one_of(platform));
            jobs.all += i64::from(there);
            jobs.for_runs += i64::from(there && runner.for_a_run);
            jobs.plain += i64::from(there && runner.started_for.is_none());
        }
        jobs
    }
}

/// SQL: the grant `g` allows what the platform `p` needs besides a place, as placement
/// asks. Binds nothing.
macro_rules! special_grants {
    () => {
        " AND (p.requires_docker_socket=0 OR g.allow_docker_socket=1)
          AND (p.requires_interactive=0 OR g.allow_interactive=1)"
    };
}

/// Every pool that runs on machines only, each of its platforms pinned by a host
/// or a tag. A pool that can use the built-in host, or any approved machine, is
/// not one.
async fn pinned_pools(connection: &mut SqliteConnection) -> Result<Vec<PinnedPool>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT pool.id AS pool_id,pool.name,pool.max_count,p.id,p.execution_os,p.architecture,
                p.cpu_millis,p.memory_mib,p.disk_bytes
           FROM pool_execution_profiles p JOIN runner_pools pool ON pool.id=p.pool_id
          WHERE p.enabled=1 AND p.archived_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM pool_execution_profiles free
                 WHERE free.pool_id=p.pool_id AND free.enabled=1 AND free.archived_at IS NULL
                   AND (free.placement!='machines' OR NOT EXISTS (
                     SELECT 1 FROM profile_host_selectors pin WHERE pin.profile_id=free.id)))
          ORDER BY pool.id,p.created_at,p.rowid",
    )
    .fetch_all(connection)
    .await?;
    let mut pools = Vec::<PinnedPool>::new();
    for row in rows {
        let id: String = row.get("pool_id");
        let platform = PinnedPlatform {
            profile: row.get("id"),
            os: row.get("execution_os"),
            architecture: row.get("architecture"),
            request: [
                row.get("cpu_millis"),
                row.get("memory_mib"),
                row.get("disk_bytes"),
            ],
        };
        match pools.last_mut() {
            Some(last) if last.id == id => last.platforms.push(platform),
            _ => pools.push(PinnedPool {
                id,
                name: row.get("name"),
                max_count: row.get("max_count"),
                platforms: vec![platform],
            }),
        }
    }
    Ok(pools)
}

/// What the machines of every pinned pool ([`pinned_pools`]) can serve, by pool
/// id: the runners that still fit on them at the pool's reservation, and the
/// runners it has there without a job. Queue ownership takes the smaller of this
/// and the pool's room under its maximum, so a pool whose machines are full, or of
/// which some are offline, passes its next job on (#400).
///
/// Only a machine that may take new work has room for a new runner
/// ([`fleet_authorized_backends!`]). A runner that is there already counts while
/// its machine is heard from, so a job doesn't move when its runner is placed. A
/// start request that still waits for a machine adds nothing: it takes room that is
/// counted as free.
///
/// A runner that was started for a run is room for that run's jobs only. It is in the
/// room for runs, and [`PinnedMachines::started`] says whose it is. One from before its
/// machine started anew is none, as in the pool's room under its maximum. Once a runner
/// has had its only job, its place is coming back and is anybody's, if the machine may
/// take a new runner. That is no longer waited for ten minutes after the job's end.
///
/// A job of a run is also served by the place of a plain runner without a job, which
/// makes way for it (#409), if the machine may take a new one and GitHub answers about
/// the runner ([`github_gives_no_answer!`](crate::github_gives_no_answer), #434).
///
/// The room of a runner of the pool that has left service is the pool's until its
/// machine gives it back, as in the pool's room under its maximum
/// ([`not_coming_back!`](crate::not_coming_back)). Otherwise a job of a run would go
/// to another pool as soon as a plain runner had made way for it.
///
/// Pools that share a machine each count all its free room, until a runner of one of
/// them is placed there. A machine counts for every repository of the pool, also when it
/// has a grant for some of them only.
pub(crate) async fn pinned_rooms(
    pool: &SqlitePool,
) -> Result<std::collections::HashMap<String, PinnedMachines>, sqlx::Error> {
    // One moment for all of it: a runner placed between two reads would count twice.
    let mut read = pool.begin().await?;
    let pinned = pinned_pools(&mut read).await?;
    if pinned.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let now = crate::now_millis();
    let (free, parents) = load_domains(&mut read, true).await?;
    // Each runner without a job that holds its room on a machine that is heard from.
    let jobless: Vec<JoblessRow> = sqlx::query_as(concat!(
        "SELECT DISTINCT runner.pool_id,runner.id,placed.host_id,runner.target_run_id,
                COALESCE(lower(runner.target_run_label),''),NOT ",
        crate::github_gives_no_answer!("runner"),
        ",runner.ephemeral=1 AND runner.last_job_id IS NOT NULL,served.execution_os,served.architecture
           FROM capacity_allocations held INDEXED BY capacity_allocations_held_idx
          CROSS JOIN workload_placements placed ON placed.id=held.placement_id
          CROSS JOIN runners runner ON runner.id=placed.workload_id
          CROSS JOIN fleet_hosts machine ON machine.id=placed.host_id
          CROSS JOIN host_backends served ON served.id=placed.backend_id
          WHERE held.state!='released' AND runner.busy=0
            AND placed.state IN ('reserved','preparing','registering','starting','running')
            AND machine.last_heartbeat_at>? AND ",
        crate::runner_in_service!("runner"),
        " AND (runner.target_run_id IS NULL OR NOT ",
        crate::runner_out_of_sight!("runner"),
        ") AND NOT EXISTS (SELECT 1 FROM workflow_jobs its_job WHERE its_job.run_id=runner.target_run_id
                             AND its_job.runner_name=runner.name AND its_job.status='in_progress')
            AND NOT (runner.ephemeral=1 AND runner.last_job_id IS NOT NULL AND NOT EXISTS (
              SELECT 1 FROM workflow_jobs had WHERE had.id=runner.last_job_id
                 AND had.completed_at>unixepoch()*1000-",
        crate::queue_timeout_millis!(),
        "))"
    ))
    .bind(now - 45_000)
    .fetch_all(&mut *read)
    .await?;
    // What each runner that has left service still holds, if that is on its way back.
    let leaving: Vec<(String, String, String, i64, i64, i64)> =
        sqlx::query_as(LEAVING).fetch_all(&mut *read).await?;
    let mut rooms = std::collections::HashMap::with_capacity(pinned.len());
    for pinned in pinned {
        let mut backends = Vec::with_capacity(pinned.platforms.len());
        for PinnedPlatform { profile, .. } in &pinned.platforms {
            backends.push(
                sqlx::query_as(concat!(
                    "SELECT DISTINCT * FROM (",
                    authorized_backends!(),
                    special_grants!(),
                    " AND ",
                    crate::fleet_profile_selects_host!("p", "b"),
                    ")"
                ))
                .bind(profile)
                .bind(now - 45_000)
                .bind(now)
                .fetch_all(&mut *read)
                .await?,
            );
        }
        // Only a machine with a backend here can take the runner that is wanted.
        let mut free = free.clone();
        for (_, host, domain, cpu, memory, disk) in
            leaving.iter().filter(|(owner, ..)| *owner == pinned.id)
        {
            if let Some(free) = free.get_mut(&(host.clone(), domain.clone())) {
                for (free, held) in free.iter_mut().zip([cpu, memory, disk]) {
                    *free += held;
                }
            }
        }
        let room = Room {
            free,
            parents: parents.clone(),
            backends,
            request: pinned.platforms.iter().map(|one| one.request).collect(),
        };
        let mut seen = std::collections::HashSet::new();
        let takes_new_work = |machine: &String| {
            room.backends
                .iter()
                .flatten()
                .any(|(host, _)| host == machine)
        };
        let jobless = jobless
            .iter()
            .filter(|(owner, runner, ..)| *owner == pinned.id && seen.insert(runner))
            .filter(|(_, _, machine, _, _, _, spent, ..)| !spent || takes_new_work(machine))
            .map(
                |(_, _, machine, run, label, answered, spent, os, architecture)| {
                    let started_for = run.filter(|_| !spent).map(|run| (run, label.clone()));
                    Jobless {
                        os: os.clone(),
                        architecture: architecture.clone(),
                        for_a_run: started_for.is_some()
                            || *spent
                            || (*answered && takes_new_work(machine)),
                        started_for,
                    }
                },
            )
            .collect();
        rooms.insert(
            pinned.id,
            PinnedMachines {
                max_count: pinned.max_count,
                platforms: pinned.platforms,
                room,
                jobless,
            },
        );
    }
    Ok(rooms)
}

/// A pool whose maximum is more than its pinned machines can hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PoolOverItsMachines {
    pub pool_id: String,
    pub pool_name: String,
    pub max_count: i64,
    /// The runners that fit on its machines at its reservation, with nothing else
    /// on them.
    pub fits: i64,
}

/// The pinned pools whose maximum is more than all their machines' budgets hold
/// (#400), by pool id. It compares settings: a machine that is offline or paused, or
/// has other pools' runners, counts in full.
///
/// # Errors
/// The read failed.
pub async fn pools_over_their_machines(
    pool: &SqlitePool,
) -> Result<Vec<PoolOverItsMachines>, sqlx::Error> {
    let mut read = pool.begin().await?;
    let pinned = pinned_pools(&mut read).await?;
    if pinned.is_empty() {
        return Ok(Vec::new());
    }
    let (free, parents) = load_domains(&mut read, false).await?;
    let mut over = Vec::new();
    for pinned in pinned {
        let mut backends = Vec::with_capacity(pinned.platforms.len());
        for PinnedPlatform { profile, .. } in &pinned.platforms {
            backends.push(
                sqlx::query_as(concat!(
                    // `fleet_authorized_backends!`, without what changes by itself.
                    "SELECT DISTINCT b.host_id,b.domain_id FROM pool_execution_profiles p
                       JOIN host_backends b ON b.runtime_kind=p.runtime_kind AND b.execution_os=p.execution_os
                                           AND b.architecture=p.architecture AND b.enabled=1
                       JOIN fleet_hosts h ON h.id=b.host_id
                       JOIN profile_ci_targets pt ON pt.profile_id=p.id AND pt.enabled=1 AND pt.revoked_at IS NULL
                       JOIN host_target_grants g ON g.host_id=h.id AND g.target_id=pt.target_id
                                                AND g.allow_schedule=1 AND g.revoked_at IS NULL
                      WHERE p.id=? AND (p.runtime_kind!='native_process' OR g.allow_native=1)
                        AND h.enrollment_state='approved' AND h.lifecycle_state!='retired'
                        AND h.deleted_at IS NULL",
                    special_grants!(),
                    " AND ",
                    crate::fleet_profile_selects_host!("p", "b")
                ))
                .bind(profile)
                .fetch_all(&mut *read)
                .await?,
            );
        }
        let mut room = Room {
            free: free.clone(),
            parents: parents.clone(),
            backends,
            request: pinned.platforms.iter().map(|one| one.request).collect(),
        };
        let fits = room.fill(pinned.max_count);
        if fits < pinned.max_count {
            over.push(PoolOverItsMachines {
                pool_id: pinned.id,
                pool_name: pinned.name,
                max_count: pinned.max_count,
                fits,
            });
        }
    }
    Ok(over)
}

/// Whether a fleet machine can plausibly take this pool's next runner now:
/// an authorized machine for the platform, and none of the pool's runners
/// already waiting for a machine on it (waiting means the machines are full).
pub async fn machine_ready(
    pool: &SqlitePool,
    pool_id: &str,
    profile_id: &str,
) -> Result<bool, FleetError> {
    let now = crate::now_millis();
    Ok(sqlx::query_scalar(concat!(
        "SELECT NOT EXISTS (SELECT 1 FROM workload_intents WHERE pool_id=? AND profile_id=? AND status='queued') AND ",
        authorized_machine!()
    ))
    .bind(pool_id)
    .bind(profile_id)
    .bind(profile_id)
    .bind(now - 45_000)
    .bind(now)
    .fetch_one(pool)
    .await?)
}

/// Whether any machine could run this platform's runners at all: one is
/// online with work authority, whether or not it has room right now.
pub async fn machine_available(pool: &SqlitePool, profile_id: &str) -> Result<bool, FleetError> {
    let now = crate::now_millis();
    Ok(
        sqlx::query_scalar(concat!("SELECT ", authorized_machine!()))
            .bind(profile_id)
            .bind(now - 45_000)
            .bind(now)
            .fetch_one(pool)
            .await?,
    )
}

/// Whether a machine the platform selects could take its next runner, whether or
/// not one has room right now: what queue ownership asks of a platform
/// ([`fleet_platform_eligible!`]).
pub async fn platform_eligible(pool: &SqlitePool, profile_id: &str) -> Result<bool, FleetError> {
    let now = crate::now_millis();
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM pool_execution_profiles profile
            WHERE profile.id=? AND profile.enabled=1 AND profile.archived_at IS NULL AND ",
        crate::fleet_platform_eligible!("profile.id"),
        ")"
    ))
    .bind(profile_id)
    .bind(now - 45_000)
    .bind(now)
    .fetch_one(pool)
    .await?)
}

/// Whether the platform's pool is first on the machines it shares (#461).
///
/// # Errors
/// The read failed.
pub async fn first_on_shared_machines(
    pool: &SqlitePool,
    profile_id: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pool_execution_profiles profile WHERE profile.id=?
            AND json_extract(profile.config_json,'$.first_on_shared_machines')=1)",
    )
    .bind(profile_id)
    .fetch_one(pool)
    .await?)
}

/// SQL: a machine for which `$takes_work` holds may run runners of the repository
/// bound second for the platform bound first ([`repository_granted`]). What
/// `$takes_work` binds comes after them.
macro_rules! repository_granted {
    ($($takes_work:expr),+) => {
        concat!(
            "SELECT EXISTS (SELECT 1 FROM pool_execution_profiles p
            JOIN host_backends b ON b.runtime_kind=p.runtime_kind AND b.execution_os=p.execution_os
                                AND b.architecture=p.architecture
            JOIN fleet_hosts h ON h.id=b.host_id
            JOIN host_target_grants g ON g.host_id=h.id AND g.allow_schedule=1 AND g.revoked_at IS NULL
            JOIN fleet_ci_targets t ON t.id=g.target_id AND t.retired_at IS NULL
            JOIN repositories r ON r.id=t.repository_id AND r.installation_id=t.installation_id
           WHERE p.id=? AND r.id=?
             AND (p.runtime_kind!='native_process' OR g.allow_native=1)
             AND (p.requires_docker_socket=0 OR g.allow_docker_socket=1)
             AND (p.requires_interactive=0 OR g.allow_interactive=1) AND ",
            crate::fleet_profile_selects_host!("p", "b"),
            " AND ",
            $($takes_work,)+
            ")"
        )
    };
}

/// Whether a machine the platform selects has the grants that admission asks for a
/// runner of repository `repository_id`, so that it takes one as soon as it can. Any
/// machine that is not retired counts, also one that is full, silent, paused or has
/// its backend off: when it is back, the run whose turn it is goes first. A run in a
/// pool of repositories for which there is none waits for nothing there (#437). A
/// grant from an earlier installation of the app is none.
///
/// # Errors
/// The read failed.
pub async fn repository_granted(
    pool: &SqlitePool,
    profile_id: &str,
    repository_id: i64,
) -> Result<bool, FleetError> {
    Ok(
        sqlx::query_scalar(repository_granted!("h.lifecycle_state!='retired'"))
            .bind(profile_id)
            .bind(repository_id)
            .fetch_one(pool)
            .await?,
    )
}

/// [`repository_granted`] by a machine that takes new work now, though it may be full.
///
/// # Errors
/// The read failed.
pub async fn repository_served_now(
    pool: &SqlitePool,
    profile_id: &str,
    repository_id: i64,
) -> Result<bool, FleetError> {
    let now = crate::now_millis();
    Ok(sqlx::query_scalar(repository_granted!(
        "b.enabled=1 AND b.readiness='ready' AND h.enrollment_state='approved'
             AND h.lifecycle_state='active' AND h.integrity_state='verified'
             AND h.pressure_state='normal' AND h.last_heartbeat_at>? AND h.authority_expires_at>? AND ",
        crate::fleet_host_takes_new_work!("h")
    ))
    .bind(profile_id)
    .bind(repository_id)
    .bind(now - 45_000)
    .bind(now)
    .fetch_one(pool)
    .await?)
}

/// The machines the platform selects that could take its next runner once they
/// have room, and whether one of them has it now.
pub async fn platform_machines(
    pool: &SqlitePool,
    profile: &Profile,
) -> Result<(Vec<String>, bool), FleetError> {
    let now = crate::now_millis();
    let machines: Vec<String> = sqlx::query_scalar(concat!(
        "SELECT DISTINCT host_id FROM (",
        crate::fleet_authorized_backends!("?"),
        " AND ",
        crate::fleet_profile_selects_host!("p", "b"),
        ")"
    ))
    .bind(&profile.id)
    .bind(now - 45_000)
    .bind(now)
    .fetch_all(pool)
    .await?;
    let mut room = Room::load(pool, std::slice::from_ref(profile)).await?;
    for backends in &mut room.backends {
        backends.retain(|(machine, _)| machines.contains(machine));
    }
    let has_room = room.slots(0) > 0;
    Ok((machines, has_room))
}

/// The pool's queued GitHub jobs that count for `profile_id`, one of
/// `profiles`. A runner for that platform should go to one of their
/// repositories: a job another platform counts would wait for this platform's
/// machines while that platform's sat idle, and its runner would cover
/// neither queue. GitLab jobs are attributed with the rest, so they take
/// their share of room and spare runners, but are not listed: they have no
/// repository.
pub async fn platform_jobs(
    pool: &SqlitePool,
    pool_id: &str,
    configured_labels: &[String],
    profiles: &[Profile],
    profile_id: &str,
) -> Result<Vec<crate::QueuedJob>, FleetError> {
    let platform = profiles.iter().position(|profile| profile.id == profile_id);
    let available = machines_available(pool, profiles).await?;
    let runners = pool_runners(pool, pool_id).await?;
    let (jobs, _) = attribute_queued_jobs(
        pool,
        pool_id,
        configured_labels,
        profiles,
        &available,
        &runners,
    )
    .await?;
    Ok(jobs
        .into_iter()
        .filter(|job| Some(job.platform) == platform)
        .filter_map(|job| job.job.github())
        .collect())
}

/// The platform for a runner registered for one run (#409): the one that
/// counts the first of the run's jobs still without a runner. `None` when no
/// platform of `profiles` runs those jobs, or none waits any more.
pub async fn run_platform<'a>(
    pool: &SqlitePool,
    pool_id: &str,
    configured_labels: &[String],
    profiles: &'a [Profile],
    run: &crate::RunTarget,
) -> Result<Option<&'a Profile>, FleetError> {
    let available = machines_available(pool, profiles).await?;
    let runners = pool_runners(pool, pool_id).await?;
    let (jobs, _) = attribute_queued_jobs(
        pool,
        pool_id,
        configured_labels,
        profiles,
        &available,
        &runners,
    )
    .await?;
    Ok(jobs
        .iter()
        .filter(|job| {
            job.run_label()
                .is_some_and(|label| label.eq_ignore_ascii_case(&run.label))
        })
        .min_by_key(|job| job.covered)
        .map(|job| &profiles[job.platform]))
}

/// The pool's fleet runners that are up or on their way: each one's platform,
/// the repository it is registered to, its label if it is registered for one
/// run (#409), and whether it is on a job. One for a run that is out of sight or has
/// its job is left out: it covers no other, and must not tie one to its platform.
async fn pool_runners(
    pool: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<sqlx::sqlite::SqliteRow>, FleetError> {
    Ok(sqlx::query(concat!(
        "SELECT i.profile_id,r.target_repository_id,r.target_run_label,r.busy
           FROM runners r JOIN workload_intents i ON i.workload_id=r.id
          WHERE r.pool_id=? AND r.deleted_at IS NULL
            AND r.status IN ('starting','online','idle','busy','paused','stopped')
            AND (r.target_run_id IS NULL OR NOT (",
        crate::runner_out_of_sight!("r"),
        " OR ",
        crate::run_runner_has_its_job!("r"),
        "))"
    ))
    .bind(pool_id)
    .fetch_all(pool)
    .await?)
}

async fn machines_available(
    pool: &SqlitePool,
    profiles: &[Profile],
) -> Result<Vec<bool>, FleetError> {
    let mut available = Vec::with_capacity(profiles.len());
    for profile in profiles {
        available.push(machine_available(pool, &profile.id).await?);
    }
    Ok(available)
}

/// A queued job of a pool with the platform it counts for.
struct AttributedJob {
    job: FleetQueuedJob,
    /// Its platform's index in the profiles.
    platform: usize,
    /// A runner on its way, or idle, takes it.
    covered: bool,
}

impl AttributedJob {
    /// The label of the job's own run, when it asks for one (#409).
    fn run_label(&self) -> Option<&str> {
        match &self.job {
            FleetQueuedJob::Github(job) => job.run_label.as_deref(),
            FleetQueuedJob::Gitlab => None,
        }
    }
}

/// The pool's queued jobs, GitHub and GitLab alike
/// ([`crate::autoscaling::fleet_queued_jobs`]), each with the platform (its
/// index in `profiles`) it counts for, and the room left on the platforms'
/// machines once they have theirs. Jobs no platform can run are left out.
///
/// A GitHub job can run on the platforms whose labels it asks for. A GitLab
/// job can run on every platform: the pool already matched its tags when it
/// took the job, and a GitLab runner is registered with exactly the pool's
/// labels, so no system label narrows it (#181).
///
/// A job counts for the platform of one of `runners` not yet on a job that
/// can take it. A job that asks for its run's own label (#409) is taken by a
/// runner with that label only, and such a runner takes no other job. Any other
/// GitHub job is taken by a runner registered to its
/// repository or to none; a GitLab job only by a runner registered to none.
/// A runner with no repository is either an organization GitHub runner or a
/// GitLab runner, and the rows don't tell them apart, so either covers a
/// GitLab job here. That is safe because a pool linked to GitLab starts only
/// GitLab runners on the fleet (the reconciler's fleet `provision` checks for
/// a GitLab connection first, and a GitLab runner has no repository), and a
/// pool not linked to GitLab owns no GitLab job. Otherwise it needs room: runners waiting for a machine take
/// theirs first, then jobs only one platform can run. A job several platforms
/// can run counts for the one with the most room left on its machines, so
/// work spreads across the fleet instead of queueing on the first platform
/// while another machine sits idle. With no room anywhere it counts for the
/// first platform with a machine available, else the first that can run it.
async fn attribute_queued_jobs(
    pool: &SqlitePool,
    pool_id: &str,
    configured_labels: &[String],
    profiles: &[Profile],
    available: &[bool],
    runners: &[sqlx::sqlite::SqliteRow],
) -> Result<(Vec<AttributedJob>, Room), FleetError> {
    let mut room = Room::load(pool, profiles).await?;
    let waiting_runners: Vec<String> = sqlx::query_scalar(
        "SELECT profile_id FROM workload_intents WHERE pool_id=? AND status='queued'",
    )
    .bind(pool_id)
    .fetch_all(pool)
    .await?;
    for profile_id in waiting_runners {
        if let Some(index) = profiles.iter().position(|profile| profile.id == profile_id) {
            room.take(index);
        }
    }
    // Per platform: the repository and the run's label, if any, of each runner
    // not yet on a job.
    // Such a runner takes a queued job it can run wherever it is.
    let mut spare = profiles
        .iter()
        .map(|profile| {
            runners
                .iter()
                .filter(|row| {
                    row.get::<String, _>("profile_id") == profile.id && !row.get::<bool, _>("busy")
                })
                .map(|row| {
                    (
                        row.get::<Option<i64>, _>("target_repository_id"),
                        row.get::<Option<String>, _>("target_run_label"),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut jobs = crate::autoscaling::fleet_queued_jobs(pool, pool_id)
        .await?
        .into_iter()
        .map(|job| {
            let platforms = (0..profiles.len())
                .filter(|index| match &job {
                    FleetQueuedJob::Github(job) => platform_supports_labels(
                        profiles[*index].input.execution_os,
                        profiles[*index].input.architecture,
                        &job.labels,
                        configured_labels,
                        // The job is already this pool's, so the pool took it
                        // on labels it offers.
                        false,
                    ),
                    FleetQueuedJob::Gitlab => true,
                })
                .collect::<Vec<_>>();
            (platforms, job)
        })
        .collect::<Vec<_>>();
    jobs.sort_by_key(|(platforms, _)| platforms.len() > 1);
    let mut attributed = Vec::with_capacity(jobs.len());
    for (platforms, job) in jobs {
        // A job a spare runner covers stays with it; counting it elsewhere
        // because that runner now takes up room would start a second runner.
        let covered = platforms.iter().copied().find(|index| {
            spare[*index]
                .iter()
                .position(|(repository, run_label)| match &job {
                    FleetQueuedJob::Github(job) => match (&job.run_label, run_label) {
                        (Some(asked), Some(carried)) => asked.eq_ignore_ascii_case(carried),
                        (None, None) => {
                            repository.is_none_or(|repository| repository == job.repository_id)
                        }
                        _ => false,
                    },
                    FleetQueuedJob::Gitlab => repository.is_none() && run_label.is_none(),
                })
                .map(|at| spare[*index].swap_remove(at))
                .is_some()
        });
        let index = covered.or_else(|| {
            let index = if let [only] = platforms.as_slice() {
                *only
            } else {
                platforms
                    .iter()
                    .copied()
                    .filter(|index| room.slots(*index) > 0)
                    .max_by_key(|index| (room.slots(*index), std::cmp::Reverse(*index)))
                    .or_else(|| platforms.iter().copied().find(|index| available[*index]))
                    .or_else(|| platforms.first().copied())?
            };
            room.take(index);
            Some(index)
        });
        if let Some(platform) = index {
            attributed.push(AttributedJob {
                job,
                platform,
                covered: covered.is_some(),
            });
        }
    }
    Ok((attributed, room))
}

/// The platform a pool's next plain runner should use (one registered for a
/// run goes where [`run_platform`] says): the one with the
/// longest-waiting prioritised job still short of a runner, else the one
/// furthest behind the queued jobs it would run, else the first with room on a
/// machine, else the first with a machine available, else the first. The flag
/// says whether that platform is behind. Each job counts for one platform, as
/// [`attribute_queued_jobs`] says. Pending GitLab jobs the pool owns count as
/// queued jobs, so a fleet GitLab pool falls behind and grows past its
/// `min_count` (#181); they are never prioritised.
pub async fn choose_platform<'a>(
    pool: &SqlitePool,
    pool_id: &str,
    configured_labels: &[String],
    queue_scale_factor: i64,
    profiles: &'a [Profile],
) -> Result<Option<(&'a Profile, bool)>, FleetError> {
    let available = machines_available(pool, profiles).await?;
    let mut queued = vec![0_i64; profiles.len()];
    // Repositories with queued jobs each platform would run.
    let mut waiting = vec![std::collections::HashSet::<i64>::new(); profiles.len()];
    // Per platform and repository: prioritised jobs, and when the oldest was
    // queued.
    let mut prioritised = vec![std::collections::HashMap::<i64, (i64, i64)>::new(); profiles.len()];
    let rows = pool_runners(pool, pool_id).await?;
    let (jobs, room) = attribute_queued_jobs(
        pool,
        pool_id,
        configured_labels,
        profiles,
        &available,
        &rows,
    )
    .await?;
    // Runners for one run and the jobs they are for (#409) take machines' room
    // above, and say nothing about how many plain runners are missing.
    let rows = rows
        .into_iter()
        .filter(|row| row.get::<Option<&str>, _>("target_run_label").is_none())
        .collect::<Vec<_>>();
    for job in jobs {
        if job.run_label().is_some() {
            continue;
        }
        let AttributedJob {
            job,
            platform: index,
            ..
        } = job;
        queued[index] += 1;
        // A GitLab job has no repository and is never prioritised.
        let FleetQueuedJob::Github(job) = job else {
            continue;
        };
        waiting[index].insert(job.repository_id);
        if job.prioritised {
            let (count, since) = prioritised[index]
                .entry(job.repository_id)
                .or_insert((0, job.queued_at));
            *count += 1;
            *since = (*since).min(job.queued_at);
        }
    }
    // An idle runner registered to a repository with no queued job its
    // platform can run cannot take another repository's job, so it doesn't
    // count toward covering the queue.
    let deficit = |index: usize| {
        let (mut active, mut busy) = (0_i64, 0_i64);
        for row in rows
            .iter()
            .filter(|row| row.get::<String, _>("profile_id") == profiles[index].id)
        {
            let is_busy = row.get::<bool, _>("busy");
            let useful = is_busy
                || row
                    .get::<Option<i64>, _>("target_repository_id")
                    .is_none_or(|repository| waiting[index].contains(&repository));
            if useful {
                active += 1;
                busy += i64::from(is_busy);
            }
        }
        busy.saturating_add(queued[index].saturating_mul(queue_scale_factor))
            .saturating_sub(active)
    };
    // When the oldest prioritised job this platform would run was queued,
    // among repositories with more of them than idle runners to take them.
    let unmet_priority = |index: usize| {
        prioritised[index]
            .iter()
            .filter(|(repository, (count, _))| {
                let idle = rows
                    .iter()
                    .filter(|row| {
                        row.get::<String, _>("profile_id") == profiles[index].id
                            && !row.get::<bool, _>("busy")
                            && row.get::<Option<i64>, _>("target_repository_id")
                                == Some(**repository)
                    })
                    .count();
                count.saturating_mul(queue_scale_factor) > i64::try_from(idle).unwrap_or(i64::MAX)
            })
            .map(|(_, (_, since))| *since)
            .min()
    };
    Ok((0..profiles.len())
        .filter_map(|index| unmet_priority(index).map(|since| (since, index)))
        .min()
        .map(|(_, index)| index)
        .or_else(|| {
            (0..profiles.len())
                .filter(|index| deficit(*index) > 0)
                .max_by_key(|index| (deficit(*index), std::cmp::Reverse(*index)))
        })
        .map(|index| (&profiles[index], true))
        .or_else(|| {
            (0..profiles.len())
                .find(|index| room.slots(*index) > 0)
                .or_else(|| (0..profiles.len()).find(|index| available[*index]))
                .or((!profiles.is_empty()).then_some(0))
                .map(|index| (&profiles[index], false))
        }))
}
