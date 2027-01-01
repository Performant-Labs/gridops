//! Application-service and admission checks over the real fleet schema.

use std::{collections::HashSet, sync::Arc, time::Duration};

use super::{AdmissionOutcome, ScanLimit, admit_operation};
use crate::{
    fleet::ids::{AuthoritySessionId, ControlPlaneIncarnation},
    fleet::{
        CiTarget, CiTargetId, FleetError, FleetService, Generation, HostEpoch, Principal,
        ProfileId, SubmissionState, SubmitIntent, WorkloadId, WorkloadKind,
        protocol::{
            agent::{AgentCommandEnvelope, AgentOperation, ExpectedAgentSession, PreparedWorkload},
            primitives::WireTimestamp,
        },
    },
    now_millis,
};
use anyhow::{Context as _, Result};
use sqlx::{Row, SqlitePool, migrate::Migrator, sqlite::SqliteConnectOptions};
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");
const HOST: &str = "10000000-0000-4000-8000-000000000001";
const BACKEND: &str = "13000000-0000-4000-8000-000000000001";
const TARGET: &str = "30000000-0000-4000-8000-000000000001";
const PROFILE: &str = "40000000-0000-4000-8000-000000000001";
const WINDOWS_HOST: &str = "20000000-0000-4000-8000-000000000001";
const WINDOWS_BACKEND: &str = "23000000-0000-4000-8000-000000000001";
const SESSION: &str = "15000000-0000-4000-8000-000000000001";

struct Database {
    pool: SqlitePool,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

impl Database {
    async fn ready() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-admission-")
            .tempdir()?;
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("test.sqlite"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        MIGRATOR.run_to(21, &pool).await?;
        sqlx::raw_sql(include_str!("../../tests/fixtures/fleet_legacy.sql"))
            .execute(&pool)
            .await?;
        MIGRATOR.run(&pool).await?;
        sqlx::raw_sql(include_str!("../../tests/fixtures/fleet_ready.sql"))
            .execute(&pool)
            .await?;
        Ok(Self { pool, directory })
    }

    async fn close(self) -> Result<()> {
        self.pool.close().await;
        self.directory.close()?;
        Ok(())
    }

    async fn open_pool(&self) -> Result<SqlitePool> {
        let options = SqliteConnectOptions::new()
            .filename(self.directory.path().join("test.sqlite"))
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        Ok(sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await?)
    }
}

async fn configure_host(database: &Database, host_id: &str, target_id: &str) -> Result<()> {
    let now = now_millis();
    sqlx::query(
        "UPDATE fleet_hosts
            SET agent_session_id='88888888-8888-4888-8888-888888888888',boot_id='boot-1',authority_incarnation='77777777-7777-4777-8777-777777777777',
                last_heartbeat_at=?,authority_expires_at=?,inventory_complete=0,pressure_state='normal',
                max_pending_prepares=64
          WHERE id=?",
    )
    .bind(now)
    .bind(now + 90_000)
    .bind(host_id)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE fleet_hosts
            SET last_inventory_at=?,inventory_complete=1,inventory_epoch=epoch,
                inventory_session_id=agent_session_id,inventory_boot_id=boot_id
          WHERE id=?",
    )
    .bind(now)
    .bind(host_id)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_target_grants (host_id,target_id,allow_schedule,revision)
         VALUES (?,?,1,1)",
    )
    .bind(host_id)
    .bind(target_id)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_user_grants (host_id,user_id,permission,revision)
         VALUES (?,?,'operator',1)",
    )
    .bind(host_id)
    .bind("legacy-admin")
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_backends
            SET capabilities_json=json_object(
                'schema_version', 1,
                'runtime_kind', runtime_kind,
                'execution_os', execution_os,
                'architecture', architecture,
                'supported_runners', json_array(
                  json_object('target_kind','github_repository','mode','ephemeral'),
                  json_object('target_kind','github_organization','mode','ephemeral'),
                  json_object('target_kind','bitbucket_workspace','mode','persistent'),
                  json_object('target_kind','bitbucket_repository','mode','persistent')
                ),
                'environments', json_array(json_object(
                  'reference','runner:fixture','readiness','ready','version',NULL
                )),
                'resources', json_object(
                  'cpu','reservation','memory','reservation','disk','estimate'
                ),
                'interactive','requires_authorized_helper',
                'docker_socket','requires_explicit_grant'
            ),
            last_probed_at=?,
            probe_epoch=(SELECT epoch FROM fleet_hosts WHERE fleet_hosts.id=host_backends.host_id),
            probe_session_id=(SELECT agent_session_id FROM fleet_hosts WHERE fleet_hosts.id=host_backends.host_id),
            probe_boot_id=(SELECT boot_id FROM fleet_hosts WHERE fleet_hosts.id=host_backends.host_id),
            probe_incarnation=(SELECT authority_incarnation FROM fleet_hosts WHERE fleet_hosts.id=host_backends.host_id)
          WHERE host_id=?",
    )
    .bind(now)
    .bind(host_id)
    .execute(&database.pool)
    .await?;
    Ok(())
}

async fn configure_default(database: &Database) -> Result<()> {
    sqlx::query(
        "INSERT INTO fleet_control_plane
         (singleton,incarnation,readiness,schema_version,protocol_min,protocol_max,updated_at)
         VALUES (1,'77777777-7777-4777-8777-777777777777','active',1,1,1,?)",
    )
    .bind(now_millis())
    .execute(&database.pool)
    .await?;
    configure_host(database, HOST, TARGET).await?;
    sqlx::query("UPDATE pool_execution_profiles SET all_authorized_hosts=1 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO bitbucket_user_grants (connection_id,user_id,permission,revision)
         VALUES ('legacy-bb','legacy-admin','admin',1)",
    )
    .execute(&database.pool)
    .await?;
    Ok(())
}

fn request(key: &str, workload_id: &str) -> Result<SubmitIntent> {
    request_for(key, workload_id, "legacy-pool", PROFILE, TARGET)
}

fn request_for(
    key: &str,
    workload_id: &str,
    pool_id: &str,
    profile_id: &str,
    target_id: &str,
) -> Result<SubmitIntent> {
    Ok(SubmitIntent {
        idempotency_key: key.to_owned(),
        pool_id: pool_id.to_owned(),
        profile_id: profile_id.parse::<ProfileId>()?,
        target_id: target_id.parse::<CiTargetId>()?,
        workload_id: workload_id.parse::<WorkloadId>()?,
        generation: Generation::new(1)?,
        kind: WorkloadKind::CiRunner,
        agent_run_id: None,
        expected_profile_revision: Some(1),
    })
}

fn principal() -> Principal {
    Principal::AuthenticatedUser {
        user_id: "legacy-admin".to_owned(),
    }
}

async fn assert_prepare_contract(
    database: &Database,
    operation_id: &str,
    expected_workload: PreparedWorkload,
    expected_profile: &str,
    expected_target: &str,
) -> Result<()> {
    let row = sqlx::query(
        "SELECT p.id AS placement_id,p.host_id,p.backend_id,p.host_epoch,p.generation,
                p.profile_revision,p.target_id,p.session_id,p.cpu_millis,p.memory_mib,p.disk_bytes,
                p.config_snapshot_json,c.id AS command_id,c.request_hash,c.payload_json,h.agent_session_id,
                h.authority_incarnation,h.authority_expires_at
           FROM workload_placements p
           JOIN host_commands c ON c.placement_id=p.id AND c.operation_id=p.intent_id
           JOIN fleet_hosts h ON h.id=p.host_id
          WHERE p.intent_id=? AND c.kind='prepare_environment'",
    )
    .bind(operation_id)
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(row.get::<String, _>("target_id"), expected_target);
    assert_eq!(row.get::<String, _>("host_id"), HOST);
    assert_eq!(row.get::<String, _>("backend_id"), BACKEND);
    let profile = sqlx::query("SELECT * FROM pool_execution_profiles WHERE id=?")
        .bind(expected_profile)
        .fetch_one(&database.pool)
        .await?;

    let payload: serde_json::Value = serde_json::from_str(row.get("payload_json"))?;
    let envelope: AgentCommandEnvelope = serde_json::from_value(payload.clone())?;
    assert_eq!(envelope.operation_id.to_string(), operation_id);
    assert_eq!(
        envelope.command_id.to_string(),
        row.get::<String, _>("command_id")
    );
    assert_eq!(envelope.request_hash, envelope.canonical_hash()?);
    assert_eq!(
        row.get::<String, _>("request_hash"),
        envelope.request_hash.as_str()
    );
    let authority = ExpectedAgentSession {
        host_id: row.get::<String, _>("host_id").parse()?,
        host_epoch: HostEpoch::new(row.get::<i64, _>("host_epoch") as u64)?,
        control_plane_incarnation: row
            .get::<String, _>("authority_incarnation")
            .parse::<ControlPlaneIncarnation>()?,
        authority_session_id: row
            .get::<String, _>("agent_session_id")
            .parse::<AuthoritySessionId>()?,
        credential_generation: Generation::new(1)?,
        authority_expires_at: WireTimestamp::from_millis(
            row.get::<i64, _>("authority_expires_at"),
        )?,
    };
    envelope.validate_against(&authority, envelope.issued_at)?;
    assert_eq!(
        envelope.expected_revision.get(),
        row.get::<i64, _>("profile_revision") as u64
    );
    assert_eq!(
        envelope.host_id.to_string(),
        row.get::<String, _>("host_id")
    );
    assert_eq!(
        envelope.host_epoch.get(),
        row.get::<i64, _>("host_epoch") as u64
    );
    match &envelope.scope {
        crate::fleet::protocol::agent::CommandScope::Placement {
            placement_id,
            backend_id,
            generation,
        } => {
            assert_eq!(
                placement_id.to_string(),
                row.get::<String, _>("placement_id")
            );
            assert_eq!(backend_id.to_string(), row.get::<String, _>("backend_id"));
            assert_eq!(generation.get(), row.get::<i64, _>("generation") as u64);
        }
        crate::fleet::protocol::agent::CommandScope::Host => {
            anyhow::bail!("prepare command carried a non-placement scope")
        }
    }

    let allocation_rows = sqlx::query(
        "SELECT id,cpu_millis,memory_mib,disk_bytes FROM capacity_allocations
          WHERE placement_id=? ORDER BY id",
    )
    .bind(row.get::<String, _>("placement_id"))
    .fetch_all(&database.pool)
    .await?;
    assert_eq!(allocation_rows.len(), 2);
    for field in ["cpu_millis", "memory_mib", "disk_bytes"] {
        assert_eq!(row.get::<i64, _>(field), profile.get::<i64, _>(field));
        for allocation in &allocation_rows {
            assert_eq!(
                allocation.get::<i64, _>(field),
                profile.get::<i64, _>(field)
            );
        }
    }
    let allocation_ids: HashSet<String> = allocation_rows
        .iter()
        .map(|allocation| allocation.get::<String, _>("id"))
        .collect();

    let snapshot: serde_json::Value = serde_json::from_str(row.get("config_snapshot_json"))?;
    for field in ["cpu_millis", "memory_mib", "disk_bytes"] {
        assert_eq!(snapshot[field], profile.get::<i64, _>(field));
    }
    for field in ["requires_interactive", "requires_docker_socket"] {
        assert_eq!(snapshot[field], profile.get::<i64, _>(field) != 0);
    }
    for field in [
        "image",
        "runtime_kind",
        "execution_os",
        "architecture",
        "mode",
    ] {
        assert_eq!(snapshot[field], profile.get::<String, _>(field));
    }
    match envelope.operation {
        AgentOperation::PrepareEnvironment(prepare) => {
            assert_eq!(prepare.execution_profile_id.to_string(), expected_profile);
            assert_eq!(
                prepare.profile_revision.get(),
                row.get::<i64, _>("profile_revision") as u64
            );
            assert_eq!(prepare.workload, expected_workload);
            assert_eq!(prepare.image.as_str(), profile.get::<String, _>("image"));
            assert_eq!(
                prepare.configuration.requires_interactive,
                profile.get::<i64, _>("requires_interactive") != 0
            );
            assert_eq!(
                prepare.configuration.requires_docker_socket,
                profile.get::<i64, _>("requires_docker_socket") != 0
            );
            assert_eq!(
                prepare.resource_request.cpu_millis(),
                row.get::<i64, _>("cpu_millis") as u32
            );
            assert_eq!(
                prepare.resource_request.memory_mib(),
                row.get::<i64, _>("memory_mib") as u64
            );
            assert_eq!(
                prepare.resource_request.disk_bytes(),
                row.get::<i64, _>("disk_bytes") as u64
            );
            assert_eq!(
                prepare
                    .allocation_ids
                    .iter()
                    .copied()
                    .map(|value| value.to_string())
                    .collect::<HashSet<_>>(),
                allocation_ids
            );
            assert_eq!(
                serde_json::to_value(&prepare.configuration)?,
                snapshot["config"]
            );
            let persisted_session: Option<String> = row.get("session_id");
            assert_eq!(
                prepare
                    .configuration
                    .session_id
                    .map(|value| value.to_string()),
                persisted_session
            );
            let target = sqlx::query(
                "SELECT kind,installation_id,repository_id FROM fleet_ci_targets WHERE id=?",
            )
            .bind(expected_target)
            .fetch_one(&database.pool)
            .await?;
            assert_eq!(
                prepare.target,
                CiTarget::GithubRepository {
                    installation_id: crate::fleet::ExternalId::new(u64::try_from(
                        target.get::<i64, _>("installation_id"),
                    )?)?,
                    repository_id: crate::fleet::ExternalId::new(u64::try_from(
                        target.get::<i64, _>("repository_id"),
                    )?)?,
                }
            );
        }
        _ => anyhow::bail!("prepare command carried a non-prepare operation"),
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM host_commands WHERE operation_id=? AND kind IN ('start_runner','execute_sandbox')",
        )
        .bind(operation_id)
        .fetch_one(&database.pool)
        .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn replays_intent_and_admits_linux_backend_on_macos_host() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;

    let service = FleetService::new(database.pool.clone());
    let principal = principal();
    let request = request("admission-test", "52000000-0000-4000-8000-000000000001")?;
    let first = service.submit_intent(&principal, request.clone()).await?;
    assert_eq!(first.state, SubmissionState::Queued);
    let replay = service.submit_intent(&principal, request).await?;
    assert_eq!(replay.operation_id, first.operation_id);
    assert_eq!(replay.state, SubmissionState::Replay);

    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 1);
    let row = sqlx::query(
        "SELECT p.host_id,p.backend_id,i.status,o.status AS operation_status,c.kind,c.request_hash,o.request_hash AS operation_hash,
                c.payload_json
           FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
           JOIN host_commands c ON c.placement_id=p.id JOIN fleet_operations o ON o.id=i.id
          WHERE i.workload_id=?",
    )
    .bind("52000000-0000-4000-8000-000000000001")
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(row.get::<String, _>("host_id"), HOST);
    assert_eq!(row.get::<String, _>("backend_id"), BACKEND);
    assert_eq!(row.get::<String, _>("status"), "admitted");
    assert_eq!(row.get::<String, _>("operation_status"), "running");
    assert_eq!(row.get::<String, _>("kind"), "prepare_environment");
    assert_ne!(
        row.get::<String, _>("request_hash"),
        row.get::<String, _>("operation_hash")
    );
    let payload: serde_json::Value = serde_json::from_str(row.get("payload_json"))?;
    assert_eq!(payload["operation"]["kind"], "prepare_environment");
    assert_eq!(payload["operation"]["execution_profile_id"], PROFILE);
    assert_eq!(
        payload["operation"]["allocation_ids"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    let envelope: AgentCommandEnvelope = serde_json::from_value(payload.clone())?;
    let now = now_millis();
    let authority = ExpectedAgentSession {
        host_id: HOST.parse()?,
        host_epoch: HostEpoch::new(1)?,
        control_plane_incarnation: "77777777-7777-4777-8777-777777777777"
            .parse::<ControlPlaneIncarnation>()?,
        authority_session_id: "88888888-8888-4888-8888-888888888888"
            .parse::<AuthoritySessionId>()?,
        credential_generation: Generation::new(1)?,
        authority_expires_at: WireTimestamp::from_millis(now + 90_000)?,
    };
    envelope.validate_against(&authority, WireTimestamp::from_millis(now)?)?;
    assert_eq!(envelope.request_hash, envelope.canonical_hash()?);
    assert_prepare_contract(
        &database,
        &first.operation_id.to_string(),
        PreparedWorkload::CiRunner,
        PROFILE,
        TARGET,
    )
    .await?;
    let snapshot_before: String = sqlx::query_scalar(
        "SELECT config_snapshot_json FROM workload_placements WHERE intent_id=?",
    )
    .bind(first.operation_id.to_string())
    .fetch_one(&database.pool)
    .await?;
    assert!(matches!(
        &envelope.operation,
        AgentOperation::PrepareEnvironment(prepare)
            if prepare.workload == PreparedWorkload::CiRunner
                && prepare.allocation_ids.len() == 2
                && prepare.resource_request.cpu_millis() == 1000
    ));
    sqlx::query("UPDATE pool_execution_profiles SET image='runner:mutated' WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    let persisted_payload: String =
        sqlx::query_scalar("SELECT payload_json FROM host_commands WHERE operation_id=?")
            .bind(first.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?;
    let persisted: serde_json::Value = serde_json::from_str(&persisted_payload)?;
    assert_eq!(persisted, payload);
    assert_eq!(persisted["operation"]["image"], "runner:fixture");
    let snapshot_after: String = sqlx::query_scalar(
        "SELECT config_snapshot_json FROM workload_placements WHERE intent_id=?",
    )
    .bind(first.operation_id.to_string())
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(snapshot_after, snapshot_before);

    database.close().await
}

#[tokio::test]
async fn independently_opened_wal_pools_admit_only_one_last_pool_slot() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=5 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE host_id=?",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    let actor = principal();
    service_a
        .submit_intent(
            &actor,
            request("race-a", "52000000-0000-4000-8000-000000000002")?,
        )
        .await?;
    service_a
        .submit_intent(
            &actor,
            request("race-b", "52000000-0000-4000-8000-000000000003")?,
        )
        .await?;

    let (first, second) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    let first = first?;
    let second = second?;
    assert_eq!(first.admitted + second.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_placements WHERE workload_id IN (?,?)",
        )
        .bind("52000000-0000-4000-8000-000000000002")
        .bind("52000000-0000-4000-8000-000000000003")
        .fetch_one(&database.pool)
        .await?,
        1
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn independently_opened_wal_pools_admit_only_one_last_physical_slot() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=50 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=2000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='11000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='12000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    let actor = principal();
    service_a
        .submit_intent(
            &actor,
            request("physical-race-a", &Uuid::new_v4().to_string())?,
        )
        .await?;
    service_a
        .submit_intent(
            &actor,
            request("physical-race-b", &Uuid::new_v4().to_string())?,
        )
        .await?;
    let (first, second) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    assert_eq!(first?.admitted + second?.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE host_id=?")
            .bind(HOST)
            .fetch_one(&database.pool)
            .await?,
        2
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn independently_opened_wal_pools_admit_only_one_last_child_slot() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=50 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='11000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=2000,memory_mib=3000,disk_bytes=4000000000
          WHERE id='12000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    let actor = principal();
    service_a
        .submit_intent(
            &actor,
            request("child-race-a", &Uuid::new_v4().to_string())?,
        )
        .await?;
    service_a
        .submit_intent(
            &actor,
            request("child-race-b", &Uuid::new_v4().to_string())?,
        )
        .await?;
    let (first, second) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    assert_eq!(first?.admitted + second?.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE host_id=?",)
            .bind(HOST)
            .fetch_one(&database.pool)
            .await?,
        2
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn ci_and_fix_admission_share_one_physical_budget() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=50 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=2000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='11000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='12000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query("UPDATE agent_runs SET status='running' WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    service_a
        .submit_intent(
            &principal(),
            request("ci-physical-race", &Uuid::new_v4().to_string())?,
        )
        .await?;
    let mut fix = request("fix-physical-race", &Uuid::new_v4().to_string())?;
    fix.kind = WorkloadKind::FixSandbox;
    fix.agent_run_id = Some("legacy-fix".to_owned());
    service_a.submit_intent(&Principal::FixAgent, fix).await?;
    let (first, second) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    assert_eq!(first?.admitted + second?.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE host_id=?")
            .bind(HOST)
            .fetch_one(&database.pool)
            .await?,
        2
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn independently_opened_wal_pools_admit_only_one_last_interactive_slot() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=50 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE host_id=?",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    sqlx::query("UPDATE pool_execution_profiles SET requires_interactive=1 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_target_grants SET allow_interactive=1 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let now = now_millis();
    sqlx::query(
        "INSERT INTO host_sessions
         (id,host_id,session_key,os_user_id,helper_state,authorized,max_jobs,last_seen_at)
         VALUES (?,?,?,?, 'ready',1,1,?)",
    )
    .bind(SESSION)
    .bind(HOST)
    .bind("fixture-session")
    .bind("fixture-user")
    .bind(now)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_session_target_grants(session_id,target_id)
         VALUES (?,?)",
    )
    .bind(SESSION)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    service_a
        .submit_intent(
            &principal(),
            request("session-race-a", &Uuid::new_v4().to_string())?,
        )
        .await?;
    service_a
        .submit_intent(
            &principal(),
            request("session-race-b", &Uuid::new_v4().to_string())?,
        )
        .await?;
    let (first, second) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    assert_eq!(first?.admitted + second?.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_placements WHERE session_id=?",
        )
        .bind(SESSION)
        .fetch_one(&database.pool)
        .await?,
        1
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn independent_runner_pools_share_one_interactive_session_slot() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let secondary_pool = "interactive-pool";
    let secondary_profile = "40000000-0000-4000-8000-000000000002";
    sqlx::query(
        "INSERT INTO runner_pools
         (id,installation_id,name,scope,labels,image,provider,providers,macos_runtime,created_at,updated_at)
         VALUES (? ,1,'Independent interactive','repository','[\"self-hosted\"]','runner:fixture','docker','[\"docker\"]','native',1,1)",
    )
    .bind(secondary_pool)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO runner_pool_repositories(pool_id,repository_id,created_at)
         VALUES (?,10,1)",
    )
    .bind(secondary_pool)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO pool_execution_profiles
         (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,
          requires_interactive,all_authorized_hosts,image,labels_json,config_json,
          cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
         VALUES (?,?,'Independent interactive profile',1,'docker','linux','arm64','ephemeral',
                 1,1,'runner:fixture','[\"self-hosted\"]','{}',1000,1024,1073741824,1,1)",
    )
    .bind(secondary_profile)
    .bind(secondary_pool)
    .execute(&database.pool)
    .await?;
    sqlx::query("INSERT INTO profile_ci_targets(profile_id,target_id) VALUES (?,?)")
        .bind(secondary_profile)
        .bind(TARGET)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE runner_pools SET max_count=50 WHERE id IN ('legacy-pool','interactive-pool')",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000 WHERE host_id=?")
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE pool_execution_profiles SET requires_interactive=1,all_authorized_hosts=1 WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_target_grants SET allow_interactive=1 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let now = now_millis();
    sqlx::query(
        "INSERT INTO host_sessions
         (id,host_id,session_key,os_user_id,helper_state,authorized,max_jobs,last_seen_at)
         VALUES (?,?,'independent-session','desktop-user','ready',1,1,?)",
    )
    .bind(SESSION)
    .bind(HOST)
    .bind(now)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_session_target_grants(session_id,target_id,revision)
         VALUES (?, ?, 1)",
    )
    .bind(SESSION)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;

    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    let first = service_a
        .submit_intent(
            &principal(),
            request_for(
                "interactive-pool-a",
                &Uuid::new_v4().to_string(),
                "legacy-pool",
                PROFILE,
                TARGET,
            )?,
        )
        .await?;
    let second = service_a
        .submit_intent(
            &principal(),
            request_for(
                "interactive-pool-b",
                &Uuid::new_v4().to_string(),
                secondary_pool,
                secondary_profile,
                TARGET,
            )?,
        )
        .await?;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let barrier_a = Arc::clone(&barrier);
    let barrier_b = Arc::clone(&barrier);
    let (admission_a, admission_b) = tokio::join!(
        async {
            barrier_a.wait().await;
            service_a
                .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
                .await
        },
        async {
            barrier_b.wait().await;
            service_b
                .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
                .await
        }
    );
    let admitted = admission_a?.admitted + admission_b?.admitted;
    assert_eq!(admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_placements WHERE session_id=?",
        )
        .bind(SESSION)
        .fetch_one(&database.pool)
        .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM host_commands WHERE kind='prepare_environment' AND operation_id IN (?,?)",
        )
        .bind(first.operation_id.to_string())
        .bind(second.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        1
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn command_outbox_failure_rolls_back_placement_and_allocations() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request("rollback", "52000000-0000-4000-8000-000000000004")?,
        )
        .await?;
    sqlx::query(
        "CREATE TRIGGER fleet_test_abort_command
         BEFORE INSERT ON host_commands
         BEGIN SELECT RAISE(ABORT,'forced test outbox failure'); END",
    )
    .execute(&database.pool)
    .await?;
    let result = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await;
    assert!(matches!(result, Err(FleetError::Database(_))));
    sqlx::query("DROP TRIGGER fleet_test_abort_command")
        .execute(&database.pool)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE intent_id=?",)
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM capacity_allocations
              WHERE placement_id IN (SELECT id FROM workload_placements WHERE intent_id=?)",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fleet_events WHERE target_id=? AND kind='placement_admitted'",
        )
        .bind(TARGET)
        .fetch_one(&database.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM host_commands WHERE operation_id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        0
    );
    let status = service
        .load_operation(&principal(), submission.operation_id)
        .await?;
    assert_eq!(status.status, "queued");
    assert_eq!(status.reason_code, None);
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE intent_id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM capacity_allocations
              WHERE placement_id=(SELECT id FROM workload_placements WHERE intent_id=?)",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fleet_events WHERE target_id=? AND kind='placement_admitted'",
        )
        .bind(TARGET)
        .fetch_one(&database.pool)
        .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM host_commands WHERE operation_id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        1
    );
    database.close().await
}

#[tokio::test]
async fn changed_idempotency_body_and_revoked_policy_are_rejected_at_the_right_stage() -> Result<()>
{
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let first_request = request("same-key", "52000000-0000-4000-8000-000000000005")?;
    service.submit_intent(&principal(), first_request).await?;
    let conflict = service
        .submit_intent(
            &principal(),
            request("same-key", "52000000-0000-4000-8000-000000000006")?,
        )
        .await;
    assert!(matches!(conflict, Err(FleetError::IdempotencyConflict)));
    sqlx::query(
        "UPDATE host_target_grants SET allow_schedule=0,revoked_at=? WHERE host_id=? AND target_id=?",
    )
    .bind(now_millis())
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason_code FROM workload_intents WHERE workload_id=?",
        )
        .bind("52000000-0000-4000-8000-000000000005")
        .fetch_one(&database.pool)
        .await?,
        "target_not_granted"
    );
    database.close().await
}

#[tokio::test]
async fn a_replaced_profile_is_staleness_and_a_disabled_pool_stays_forbidden() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());

    // A runner waits while the pool's profile is replaced. The archived row
    // must read as staleness so admission parks the intent with
    // stale_profile_revision (which the reconciler re-plans) — not forbidden.
    let superseded = service
        .submit_intent(
            &principal(),
            request("superseded", "52000000-0000-4000-8000-000000000009")?,
        )
        .await?;
    sqlx::query("UPDATE pool_execution_profiles SET enabled=0 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO pool_execution_profiles
           (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
            requires_interactive,requires_docker_socket,all_authorized_hosts,preference,image,
            labels_json,config_json,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
         SELECT '41000000-0000-4000-8000-000000000001',pool_id,name,1,1,runtime_kind,
                execution_os,architecture,mode,requires_interactive,requires_docker_socket,
                all_authorized_hosts,preference,image,labels_json,config_json,cpu_millis,
                memory_mib,disk_bytes,?,?
           FROM pool_execution_profiles WHERE id=?",
    )
    .bind(now_millis())
    .bind(now_millis())
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO profile_ci_targets (profile_id,target_id,enabled,revoked_at)
         SELECT '41000000-0000-4000-8000-000000000001',target_id,enabled,revoked_at
           FROM profile_ci_targets WHERE profile_id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status,reason_code FROM workload_intents WHERE id=?")
            .bind(superseded.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?;
    assert_eq!(status, "queued");
    assert_eq!(reason.as_deref(), Some("stale_profile_revision"));

    // Submitting against the archived profile is staleness too, so a
    // controller retrying with the old identity learns to re-read the pool.
    let stale = service
        .submit_intent(
            &principal(),
            request("superseded-submit", "52000000-0000-4000-8000-00000000000a")?,
        )
        .await;
    assert!(
        matches!(stale, Err(FleetError::StaleProfileRevision)),
        "submitting against an archived, replaced profile must fail as stale: {stale:?}"
    );

    // A pool whose every profile ends up disabled is a policy refusal, not
    // staleness: the intent queued against the last enabled one parks as
    // forbidden until fleet execution is enabled again.
    let disabled = service
        .submit_intent(
            &principal(),
            request_for(
                "disabled-pool",
                "52000000-0000-4000-8000-00000000000b",
                "legacy-pool",
                "41000000-0000-4000-8000-000000000001",
                TARGET,
            )?,
        )
        .await?;
    sqlx::query("UPDATE pool_execution_profiles SET enabled=0 WHERE id=?")
        .bind("41000000-0000-4000-8000-000000000001")
        .execute(&database.pool)
        .await?;
    service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status,reason_code FROM workload_intents WHERE id=?")
            .bind(disabled.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?;
    assert_eq!(status, "queued");
    assert_eq!(reason.as_deref(), Some("forbidden"));
    Ok(())
}

#[tokio::test]
async fn stale_profile_and_unknown_allocation_keep_demand_queued() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let stale = service
        .submit_intent(
            &principal(),
            request("stale-profile", "52000000-0000-4000-8000-000000000007")?,
        )
        .await?;
    sqlx::query("UPDATE pool_execution_profiles SET revision=2 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM workload_intents WHERE id=?",)
            .bind(stale.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "queued"
    );
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(stale.operation_id.to_string())
        .execute(&database.pool)
        .await?;

    sqlx::query("UPDATE pool_execution_profiles SET revision=1 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    let admitted = service
        .submit_intent(
            &principal(),
            request("unknown-first", "52000000-0000-4000-8000-000000000008")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    sqlx::query(
        "UPDATE capacity_allocations SET state='uncertain'
          WHERE placement_id=(SELECT id FROM workload_placements WHERE intent_id=?)",
    )
    .bind(admitted.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    service
        .submit_intent(
            &principal(),
            request("unknown-second", "52000000-0000-4000-8000-000000000009")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_placements p JOIN capacity_allocations a ON a.placement_id=p.id
              JOIN workload_intents i ON i.id=p.intent_id
             WHERE i.workload_id=? AND a.state='uncertain'",
        )
        .bind("52000000-0000-4000-8000-000000000008")
        .fetch_one(&database.pool)
        .await?,
        2
    );
    database.close().await
}

#[tokio::test]
async fn linux_execution_uses_a_windows_physical_host() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    configure_host(&database, WINDOWS_HOST, TARGET).await?;
    sqlx::query(
        "UPDATE pool_execution_profiles SET architecture='x64',all_authorized_hosts=1 WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request("windows-linux", "52000000-0000-4000-8000-000000000010")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    let row = sqlx::query("SELECT host_id,backend_id FROM workload_placements WHERE intent_id=?")
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?;
    assert_eq!(row.get::<String, _>("host_id"), WINDOWS_HOST);
    assert_eq!(row.get::<String, _>("backend_id"), WINDOWS_BACKEND);
    database.close().await
}

#[tokio::test]
async fn interactive_session_capacity_is_shared_across_queued_demand() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let now = now_millis();
    sqlx::query("UPDATE pool_execution_profiles SET requires_interactive=1 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_target_grants SET allow_interactive=1 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=10000,memory_mib=10000,disk_bytes=107374182400
          WHERE id='12000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_sessions
         (id,host_id,session_key,os_user_id,helper_state,authorized,max_jobs,last_seen_at)
         VALUES (?,?,'session-key','desktop-user','ready',1,1,?)",
    )
    .bind(SESSION)
    .bind(HOST)
    .bind(now)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_session_target_grants (session_id,target_id,revision)
         VALUES (?, ?, 1)",
    )
    .bind(SESSION)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("session-a", "52000000-0000-4000-8000-000000000011")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    service
        .submit_intent(
            &principal(),
            request("session-b", "52000000-0000-4000-8000-000000000012")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
              WHERE i.workload_id=?",
        )
        .bind("52000000-0000-4000-8000-000000000012")
        .fetch_one(&database.pool)
        .await?,
        0
    );
    database.close().await
}

#[tokio::test]
async fn missing_backend_capability_evidence_keeps_demand_queued() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE host_backends SET capabilities_json='{}' WHERE host_id=?")
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("missing-capability", "52000000-0000-4000-8000-000000000009")?,
        )
        .await?;

    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0);
    assert_eq!(report.queued, 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason_code FROM workload_intents WHERE workload_id=?",
        )
        .bind("52000000-0000-4000-8000-000000000009")
        .fetch_one(&database.pool)
        .await?,
        "capability_unverified"
    );
    database.close().await
}

#[tokio::test]
async fn replay_and_status_recheck_current_installation_permission() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let intent = request("auth-recheck", "52000000-0000-4000-8000-000000000013")?;
    let submission = service.submit_intent(&principal(), intent.clone()).await?;

    sqlx::query("UPDATE users SET role='user' WHERE id='legacy-admin'")
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE user_installations SET permission='read' WHERE user_id='legacy-admin' AND installation_id=1",
    )
    .execute(&database.pool)
    .await?;
    assert!(matches!(
        service.submit_intent(&principal(), intent).await,
        Err(FleetError::Forbidden)
    ));
    assert!(matches!(
        service
            .load_operation(&principal(), submission.operation_id)
            .await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn paused_control_plane_leaves_intent_queued() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE fleet_control_plane SET readiness='paused'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request(
                "paused-control-plane",
                "52000000-0000-4000-8000-000000000014",
            )?,
        )
        .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM workload_intents WHERE workload_id=?",)
            .bind("52000000-0000-4000-8000-000000000014")
            .fetch_one(&database.pool)
            .await?,
        "queued"
    );
    database.close().await
}

/// A pool being deleted gets no new placement: one would stop the deletion,
/// or lose its rows to it. Its queued work says the pool is being deleted,
/// not paused, though marking sets both (#402).
#[tokio::test]
async fn a_pool_being_deleted_gets_no_new_placement() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("deleting-pool", "52000000-0000-4000-8000-000000000402")?,
        )
        .await?;
    // What marking the pool writes (`targets::mark_pool_deleting`).
    sqlx::query("UPDATE runner_pools SET paused=1,state='deleting' WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    let placements: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workload_placements WHERE workload_id=?")
            .bind("52000000-0000-4000-8000-000000000402")
            .fetch_one(&database.pool)
            .await?;
    assert_eq!((report.admitted, placements), (0, 0));
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason_code FROM workload_intents WHERE workload_id=?",
        )
        .bind("52000000-0000-4000-8000-000000000402")
        .fetch_one(&database.pool)
        .await?,
        "pool_deleting"
    );
    database.close().await
}

#[tokio::test]
async fn missing_legacy_and_restoring_control_plane_states_keep_work_queued() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    sqlx::query("DELETE FROM fleet_control_plane")
        .execute(&database.pool)
        .await?;
    let missing = service
        .submit_intent(
            &principal(),
            request("control-plane-missing", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(missing.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(missing.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO fleet_control_plane
         (singleton,incarnation,readiness,schema_version,protocol_min,protocol_max,updated_at)
         VALUES (1,'77777777-7777-4777-8777-777777777777','legacy',1,1,1,?)",
    )
    .bind(now_millis())
    .execute(&database.pool)
    .await?;
    let legacy = service
        .submit_intent(
            &principal(),
            request("control-plane-legacy", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(legacy.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(legacy.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE fleet_control_plane SET readiness='restoring'")
        .execute(&database.pool)
        .await?;
    let restoring = service
        .submit_intent(
            &principal(),
            request("control-plane-restoring", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        service
            .load_operation(&principal(), restoring.operation_id)
            .await?
            .reason_code
            .as_deref(),
        Some("control_plane_not_ready")
    );
    database.close().await
}

#[tokio::test]
async fn control_plane_storage_failure_propagates_without_queued_rejection() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request(
                "control-plane-storage-failure",
                "52000000-0000-4000-8000-000000000099",
            )?,
        )
        .await?;
    sqlx::query("DROP TABLE fleet_control_plane")
        .execute(&database.pool)
        .await?;

    let result = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await;
    assert!(matches!(result, Err(FleetError::Database(_))));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM workload_intents WHERE id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "queued"
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM workload_intents WHERE id=?",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        None
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM fleet_operations WHERE id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "queued"
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM fleet_operations WHERE id=?",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        None
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fleet_events WHERE target_id=? AND kind='placement_admitted'",
        )
        .bind(TARGET)
        .fetch_one(&database.pool)
        .await?,
        0
    );
    for query in [
        "SELECT COUNT(*) FROM workload_placements WHERE intent_id=?",
        "SELECT COUNT(*) FROM capacity_allocations WHERE placement_id IN (SELECT id FROM workload_placements WHERE intent_id=?)",
        "SELECT COUNT(*) FROM host_commands WHERE operation_id=?",
    ] {
        let value = sqlx::query_scalar::<_, i64>(query)
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?;
        assert_eq!(value, 0, "{query}");
    }
    database.close().await
}

#[tokio::test]
async fn future_heartbeat_and_stale_inventory_identity_are_not_fresh() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let now = now_millis();
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
        .bind(now + 1_000)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("future-heartbeat", "52000000-0000-4000-8000-000000000018")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE fleet_hosts
            SET last_heartbeat_at=?,inventory_complete=0,inventory_session_id='stale-session'
          WHERE id=?",
    )
    .bind(now_millis())
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    database.close().await
}

#[tokio::test]
async fn service_enforces_strict_freshness_and_probe_authority_identity() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let exact = service
        .submit_intent(
            &principal(),
            request("exact-heartbeat", &Uuid::new_v4().to_string())?,
        )
        .await?;
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
        .bind(now_millis() - 45_000)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(exact.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(exact.operation_id.to_string())
        .execute(&database.pool)
        .await?;

    let now = now_millis();
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
        .bind(now)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_backends
            SET probe_epoch=(SELECT epoch FROM fleet_hosts WHERE id=host_backends.host_id)+1
          WHERE host_id=?",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    let mismatched = service
        .submit_intent(
            &principal(),
            request("probe-epoch-mismatch", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        service
            .load_operation(&principal(), mismatched.operation_id)
            .await?
            .reason_code
            .as_deref(),
        Some("stale_inventory")
    );
    database.close().await
}

#[tokio::test]
async fn service_rejects_probe_boot_session_and_incarnation_rebindings() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    for (key, column, value) in [
        ("probe-boot-mismatch", "probe_boot_id", "other-boot"),
        (
            "probe-session-mismatch",
            "probe_session_id",
            "99999999-9999-4999-8999-999999999999",
        ),
        (
            "probe-incarnation-mismatch",
            "probe_incarnation",
            "99999999-9999-4999-8999-999999999998",
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE host_backends SET {column}=? WHERE host_id=?"
        )))
        .bind(value)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
        let submission = service
            .submit_intent(&principal(), request(key, &Uuid::new_v4().to_string())?)
            .await?;
        assert_eq!(
            service
                .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
                .await?
                .admitted,
            0
        );
        assert_eq!(
            service
                .load_operation(&principal(), submission.operation_id)
                .await?
                .reason_code
                .as_deref(),
            Some("stale_inventory")
        );
        sqlx::query(
            "UPDATE host_backends
                SET probe_session_id=(SELECT agent_session_id FROM fleet_hosts WHERE id=host_backends.host_id),
                    probe_boot_id=(SELECT boot_id FROM fleet_hosts WHERE id=host_backends.host_id),
                    probe_incarnation=(SELECT authority_incarnation FROM fleet_hosts WHERE id=host_backends.host_id)
              WHERE host_id=?",
        )
        .bind(HOST)
        .execute(&database.pool)
        .await?;
        sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
            .bind(submission.operation_id.to_string())
            .execute(&database.pool)
            .await?;
        sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
            .bind(submission.operation_id.to_string())
            .execute(&database.pool)
            .await?;
    }
    database.close().await
}

#[tokio::test]
async fn interactive_session_freshness_helper_and_target_grant_are_authoritative() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE pool_execution_profiles SET requires_interactive=1 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_target_grants SET allow_interactive=1 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_sessions
         (id,host_id,session_key,os_user_id,helper_state,authorized,max_jobs,last_seen_at)
         VALUES (?,?,?,?, 'ready',1,1,?)",
    )
    .bind(SESSION)
    .bind(HOST)
    .bind("freshness-session")
    .bind("fixture-user")
    .bind(now_millis() - 45_000)
    .execute(&database.pool)
    .await?;
    sqlx::query("INSERT INTO host_session_target_grants(session_id,target_id) VALUES (?,?)")
        .bind(SESSION)
        .bind(TARGET)
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    let exact = service
        .submit_intent(
            &principal(),
            request("exact-session", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(exact.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(exact.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE host_sessions SET last_seen_at=? WHERE id=?")
        .bind(now_millis() + 1_000)
        .bind(SESSION)
        .execute(&database.pool)
        .await?;
    let future = service
        .submit_intent(
            &principal(),
            request("future-session", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(future.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(future.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE host_sessions SET last_seen_at=?,helper_state='unavailable' WHERE id=?")
        .bind(now_millis())
        .bind(SESSION)
        .execute(&database.pool)
        .await?;
    let unavailable = service
        .submit_intent(
            &principal(),
            request("helper-unavailable", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(unavailable.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_intents SET status='cancelled' WHERE id=?")
        .bind(unavailable.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE host_sessions SET helper_state='ready' WHERE id=?")
        .bind(SESSION)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_session_target_grants SET revoked_at=? WHERE session_id=? AND target_id=?",
    )
    .bind(now_millis())
    .bind(SESSION)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let revoked = service
        .submit_intent(
            &principal(),
            request("session-grant-revoked", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        service
            .load_operation(&principal(), revoked.operation_id)
            .await?
            .status,
        "queued"
    );
    database.close().await
}

#[tokio::test]
async fn native_and_socket_feature_grants_are_independent() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    sqlx::query(
        "UPDATE pool_execution_profiles
            SET runtime_kind='native_process',execution_os='macos',architecture='arm64',
                requires_docker_socket=0,requires_interactive=0
          WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    let native_denied = service
        .submit_intent(
            &principal(),
            request("native-grant-denied", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query("UPDATE host_target_grants SET allow_native=1 WHERE host_id=? AND target_id=?")
        .bind(HOST)
        .bind(TARGET)
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service
            .load_operation(&principal(), native_denied.operation_id)
            .await?
            .status,
        "queued"
    );
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        service
            .load_operation(&principal(), native_denied.operation_id)
            .await?
            .status,
        "running"
    );
    let native_allowed = service
        .submit_intent(
            &principal(),
            request("native-grant-allowed", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        service
            .load_operation(&principal(), native_allowed.operation_id)
            .await?
            .status,
        "running"
    );

    sqlx::query(
        "UPDATE pool_execution_profiles
            SET runtime_kind='docker',execution_os='linux',architecture='arm64',
                requires_docker_socket=1
          WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_target_grants SET allow_docker_socket=0 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    let socket_denied = service
        .submit_intent(
            &principal(),
            request("socket-grant-denied", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE host_target_grants SET allow_docker_socket=1 WHERE host_id=? AND target_id=?",
    )
    .bind(HOST)
    .bind(TARGET)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=4000,memory_mib=4096,disk_bytes=100000000000
          WHERE id='12000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE id='11000000-0000-4000-8000-000000000001'",
    )
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        service
            .load_operation(&principal(), socket_denied.operation_id)
            .await?
            .status,
        "running"
    );
    let socket_allowed = service
        .submit_intent(
            &principal(),
            request("socket-grant-allowed", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        service
            .load_operation(&principal(), socket_allowed.operation_id)
            .await?
            .status,
        "running"
    );
    database.close().await
}

#[tokio::test]
async fn host_allowlist_and_tags_are_both_required() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE pool_execution_profiles SET all_authorized_hosts=0 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(r#"UPDATE fleet_hosts SET tags_json='{"region":"za"}' WHERE id=?"#)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    sqlx::query("INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES (?,'host',?)")
        .bind(PROFILE)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO profile_host_selectors (profile_id,kind,tag_key,tag_value)
         VALUES (?,'tag','region','us')",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("selector-negative", "52000000-0000-4000-8000-000000000015")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE profile_host_selectors SET tag_value='za' WHERE profile_id=? AND kind='tag'",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    database.close().await
}

#[tokio::test]
async fn charged_failed_placement_releases_only_after_proof() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=5 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    let first = service
        .submit_intent(
            &principal(),
            request("proof-first", "52000000-0000-4000-8000-000000000016")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    sqlx::query("UPDATE workload_placements SET state='failed' WHERE intent_id=?")
        .bind(first.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    service
        .submit_intent(
            &principal(),
            request("proof-second", "52000000-0000-4000-8000-000000000017")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE workload_placements
            SET local_absence_proven_at=?,delayed_starts_excluded_at=?
          WHERE intent_id=?",
    )
    .bind(now_millis())
    .bind(now_millis())
    .bind(first.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE capacity_allocations
            SET state='released',released_at=?
          WHERE placement_id=(SELECT id FROM workload_placements WHERE intent_id=?)
            AND domain_id='11000000-0000-4000-8000-000000000001'",
    )
    .bind(now_millis())
    .bind(first.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    sqlx::query(
        "UPDATE workload_placements SET upstream_cleanup_state='pending' WHERE intent_id=?",
    )
    .bind(first.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations
            SET state='released',released_at=?
          WHERE placement_id=(SELECT id FROM workload_placements WHERE intent_id=?)
            AND domain_id='12000000-0000-4000-8000-000000000001'",
    )
    .bind(now_millis())
    .bind(first.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    database.close().await
}

#[tokio::test]
async fn injected_socket_and_session_flags_are_rejected_as_profile_configuration() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    sqlx::query(
        "UPDATE pool_execution_profiles
            SET config_json='{\"requires_docker_socket\":true}'
          WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    let socket = service
        .submit_intent(
            &principal(),
            request("config-socket", "52000000-0000-4000-8000-000000000019")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(socket.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "invalid_profile"
    );

    sqlx::query("UPDATE pool_execution_profiles SET config_json=? WHERE id=?")
        .bind(format!(
            r#"{{"requires_interactive":true,"session_id":"{SESSION}"}}"#
        ))
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    let interactive = service
        .submit_intent(
            &principal(),
            request("config-session", "52000000-0000-4000-8000-000000000020")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT session_id FROM workload_placements WHERE intent_id=?",
        )
        .bind(interactive.operation_id.to_string())
        .fetch_optional(&database.pool)
        .await?,
        None
    );
    database.close().await
}

#[tokio::test]
async fn malformed_capabilities_and_probe_identity_leave_demand_queued() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query(
        "UPDATE host_backends SET capabilities_json='{\"not_a_capability\":false}' WHERE host_id=?",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request(
                "capability-negative",
                "52000000-0000-4000-8000-000000000021",
            )?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM fleet_operations WHERE id=?"
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        Some("capability_unverified".to_owned())
    );
    database.close().await
}

#[tokio::test]
async fn controller_fix_policy_requires_live_run_and_deduplicates() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let mut request = request("fix-terminal", "52000000-0000-4000-8000-000000000022")?;
    request.kind = WorkloadKind::FixSandbox;
    request.agent_run_id = Some("legacy-fix".to_owned());
    assert!(matches!(
        service
            .submit_intent(&Principal::FixAgent, request.clone())
            .await,
        Err(FleetError::Forbidden)
    ));
    sqlx::query("UPDATE agent_runs SET status='running' WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    request.idempotency_key = "fix-live".to_owned();
    let live = service
        .submit_intent(&Principal::FixAgent, request.clone())
        .await?;
    assert!(matches!(
        service
            .submit_intent(
                &Principal::Autoscaler,
                SubmitIntent {
                    idempotency_key: "fix-duplicate".to_owned(),
                    ..request
                },
            )
            .await,
        Err(FleetError::IdempotencyConflict)
    ));
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT kind FROM host_commands WHERE operation_id=?",)
            .bind(live.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "prepare_environment"
    );
    assert_prepare_contract(
        &database,
        &live.operation_id.to_string(),
        PreparedWorkload::FixSandbox,
        PROFILE,
        TARGET,
    )
    .await?;
    let fix_snapshot_before: String = sqlx::query_scalar(
        "SELECT config_snapshot_json FROM workload_placements WHERE intent_id=?",
    )
    .bind(live.operation_id.to_string())
    .fetch_one(&database.pool)
    .await?;
    let fix_payload_before: serde_json::Value = serde_json::from_str(
        &sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM host_commands WHERE operation_id=?",
        )
        .bind(live.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
    )?;
    sqlx::query("UPDATE pool_execution_profiles SET image='runner:mutated-fix' WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    let fix_payload: serde_json::Value = serde_json::from_str(
        &sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM host_commands WHERE operation_id=?",
        )
        .bind(live.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
    )?;
    assert_eq!(fix_payload, fix_payload_before);
    assert_eq!(fix_payload["operation"]["image"], "runner:fixture");
    let fix_snapshot_after: String = sqlx::query_scalar(
        "SELECT config_snapshot_json FROM workload_placements WHERE intent_id=?",
    )
    .bind(live.operation_id.to_string())
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(fix_snapshot_after, fix_snapshot_before);
    database.close().await
}

#[tokio::test]
async fn distinct_fix_workloads_concurrently_deduplicate_by_live_run() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE agent_runs SET status='running',cancel_requested=0 WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    let service_a = FleetService::new(database.pool.clone());
    let pool_b = database.open_pool().await?;
    let service_b = FleetService::new(pool_b.clone());
    let workload_a = Uuid::new_v4().to_string();
    let workload_b = Uuid::new_v4().to_string();
    let mut request_a = request_for(
        "fix-concurrent-a",
        &workload_a,
        "legacy-pool",
        PROFILE,
        TARGET,
    )?;
    request_a.kind = WorkloadKind::FixSandbox;
    request_a.agent_run_id = Some("legacy-fix".to_owned());
    let mut request_b = request_for(
        "fix-concurrent-b",
        &workload_b,
        "legacy-pool",
        PROFILE,
        TARGET,
    )?;
    request_b.kind = WorkloadKind::FixSandbox;
    request_b.agent_run_id = Some("legacy-fix".to_owned());
    let (first, second) = tokio::join!(
        service_a.submit_intent(&Principal::FixAgent, request_a),
        service_b.submit_intent(&Principal::FixAgent, request_b)
    );
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    assert!(
        first
            .as_ref()
            .err()
            .or(second.as_ref().err())
            .is_some_and(|error| matches!(error, FleetError::IdempotencyConflict))
    );
    let (admit_a, admit_b) = tokio::join!(
        service_a.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?),
        service_b.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
    );
    assert_eq!(admit_a?.admitted + admit_b?.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM workload_intents WHERE kind='fix_sandbox' AND agent_run_id='legacy-fix'",
        )
        .fetch_one(&database.pool)
        .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fleet_operations WHERE principal_kind='fix_agent'",
        )
        .fetch_one(&database.pool)
        .await?,
        1
    );
    pool_b.close().await;
    database.close().await
}

#[tokio::test]
async fn fix_cancel_and_run_repository_ownership_are_current_policy_gates() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    sqlx::query("UPDATE agent_runs SET status='running',cancel_requested=1 WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    let mut cancelled = request("fix-cancel-requested", &Uuid::new_v4().to_string())?;
    cancelled.kind = WorkloadKind::FixSandbox;
    cancelled.agent_run_id = Some("legacy-fix".to_owned());
    assert!(matches!(
        service.submit_intent(&Principal::FixAgent, cancelled).await,
        Err(FleetError::Forbidden)
    ));

    // Both actors have every pool/target grant. Only requested_by differs;
    // changing it back then proves the same live request is otherwise valid.
    sqlx::query("UPDATE agent_runs SET cancel_requested=0 WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    sqlx::query("INSERT INTO users (id,github_id,login,access_token,last_login_at,created_at,updated_at,role) VALUES ('permitted-other-owner',4568,'permitted-other-owner','sealed-fixture',1,1,1,'member')")
        .execute(&database.pool).await?;
    sqlx::query("INSERT INTO user_installations(user_id,installation_id,permission,created_at) VALUES ('permitted-other-owner',1,'admin',1),('permitted-other-owner',2,'admin',1)")
        .execute(&database.pool).await?;
    sqlx::query("INSERT INTO bitbucket_user_grants(connection_id,user_id,permission,revision) VALUES ('legacy-bb','permitted-other-owner','admin',1)")
        .execute(&database.pool).await?;
    sqlx::query("INSERT INTO host_user_grants(host_id,user_id,permission,revision) VALUES (?,'permitted-other-owner','operator',1)")
        .bind(HOST).execute(&database.pool).await?;
    let other_owner = Principal::AuthenticatedUser {
        user_id: "permitted-other-owner".to_owned(),
    };
    let mut owned = request("fix-owner-only", &Uuid::new_v4().to_string())?;
    owned.kind = WorkloadKind::FixSandbox;
    owned.agent_run_id = Some("legacy-fix".to_owned());
    assert!(matches!(
        service.submit_intent(&other_owner, owned.clone()).await,
        Err(FleetError::Forbidden)
    ));
    sqlx::query("UPDATE agent_runs SET requested_by='permitted-other-owner' WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service.submit_intent(&other_owner, owned).await?.state,
        SubmissionState::Queued
    );

    // The foreign repository has its own job/run, avoiding the live-run-per-job
    // uniqueness constraint so the target identity is the gate being exercised.
    sqlx::query("INSERT INTO workflow_runs (id,repository_id,workflow_id,workflow_name,run_number,run_attempt,event,status,head_branch,head_sha,actor_login,html_url,github_created_at,github_updated_at,created_at,updated_at) VALUES (21,11,5,'Foreign workflow',1,1,'push','completed','main','fixture-sha','fixture-user','https://example.invalid/foreign-run',1,1,1,1)")
        .execute(&database.pool).await?;
    sqlx::query("INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,html_url,created_at,updated_at) VALUES (31,21,'Foreign job','completed','failure','https://example.invalid/foreign-job',1,1)")
        .execute(&database.pool).await?;

    sqlx::query(
        "INSERT INTO agent_runs
         (id,job_id,run_id,repository_id,trigger,status,requested_by,created_at,updated_at)
         VALUES ('foreign-repository-fix',31,21,11,'manual','running','legacy-admin',1,1)",
    )
    .execute(&database.pool)
    .await?;
    let mut foreign = request("fix-foreign-repository", &Uuid::new_v4().to_string())?;
    foreign.kind = WorkloadKind::FixSandbox;
    foreign.agent_run_id = Some("foreign-repository-fix".to_owned());
    assert!(matches!(
        service.submit_intent(&principal(), foreign).await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn absent_revision_is_distinct_and_zero_revision_is_invalid() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let mut request = request("revision-distinct", "52000000-0000-4000-8000-000000000023")?;
    request.expected_profile_revision = None;
    service.submit_intent(&principal(), request.clone()).await?;
    request.expected_profile_revision = Some(0);
    assert!(matches!(
        service.submit_intent(&principal(), request).await,
        Err(FleetError::InvalidRequest(_))
    ));
    database.close().await
}

#[tokio::test]
async fn request_boundaries_reject_invalid_keys_and_noninitial_generations() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let oversized = "x".repeat(129);
    for key in ["", "contains\nnewline", oversized.as_str()] {
        assert!(matches!(
            service
                .submit_intent(
                    &principal(),
                    SubmitIntent {
                        idempotency_key: key.to_owned(),
                        workload_id: Uuid::new_v4().to_string().parse()?,
                        ..request("valid-boundary", &Uuid::new_v4().to_string())?
                    },
                )
                .await,
            Err(FleetError::InvalidRequest(_))
        ));
    }
    let mut generation = request("generation-two", &Uuid::new_v4().to_string())?;
    generation.generation = Generation::new(2)?;
    assert!(matches!(
        service.submit_intent(&principal(), generation).await,
        Err(FleetError::InvalidRequest(_))
    ));
    let workload_id = Uuid::new_v4().to_string();
    let first = service
        .submit_intent(&principal(), request("workload-first", &workload_id)?)
        .await?;
    assert!(matches!(
        service
            .submit_intent(&principal(), request("workload-second", &workload_id)?)
            .await,
        Err(FleetError::IdempotencyConflict)
    ));
    assert_eq!(
        service
            .submit_intent(&principal(), request("workload-first", &workload_id)?)
            .await?
            .operation_id,
        first.operation_id
    );
    database.close().await
}

#[tokio::test]
async fn revoked_head_is_durable_and_does_not_rollback_controller_work() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    service
        .submit_intent(
            &principal(),
            request("revoked-head", "52000000-0000-4000-8000-000000000024")?,
        )
        .await?;
    let valid = service
        .submit_intent(
            &Principal::Reconciler,
            request("controller-work", "52000000-0000-4000-8000-000000000025")?,
        )
        .await?;
    sqlx::query("DELETE FROM user_installations WHERE user_id='legacy-admin'")
        .execute(&database.pool)
        .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 1);
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM fleet_operations WHERE id=?"
        )
        .bind(valid.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        None::<String>
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workload_placements WHERE intent_id=?",)
            .bind(valid.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        1
    );
    database.close().await
}

#[tokio::test]
async fn target_membership_is_reauthorized_during_admission() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request("target-recheck", "52000000-0000-4000-8000-000000000026")?,
        )
        .await?;
    sqlx::query(
        "DELETE FROM runner_pool_repositories WHERE pool_id='legacy-pool' AND repository_id=10",
    )
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(submission.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "forbidden"
    );
    database.close().await
}

#[tokio::test]
async fn secondary_installation_repository_association_is_currently_authorized() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let secondary = "30000000-0000-4000-8000-000000000003";
    sqlx::query(
        "INSERT INTO fleet_ci_targets
         (id,kind,canonical_key,installation_id,repository_id)
         VALUES (?,'github_repository','github:2:11',2,11)",
    )
    .bind(secondary)
    .execute(&database.pool)
    .await?;
    sqlx::query("INSERT INTO profile_ci_targets(profile_id,target_id) VALUES (?,?)")
        .bind(PROFILE)
        .bind(secondary)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO host_target_grants (host_id,target_id,allow_schedule,revision)
         VALUES (?, ?, 1, 1)",
    )
    .bind(HOST)
    .bind(secondary)
    .execute(&database.pool)
    .await?;
    let mut secondary_request = request("secondary-installation", &Uuid::new_v4().to_string())?;
    secondary_request.target_id = secondary.parse()?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(&principal(), secondary_request.clone())
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );

    sqlx::query(
        "DELETE FROM runner_pool_repositories
          WHERE pool_id='legacy-pool' AND repository_id=11",
    )
    .execute(&database.pool)
    .await?;
    assert!(matches!(
        service
            .submit_intent(&principal(), secondary_request.clone())
            .await,
        Err(FleetError::Forbidden)
    ));
    assert!(matches!(
        service
            .load_operation(&principal(), submission.operation_id)
            .await,
        Err(FleetError::Forbidden)
    ));
    sqlx::query(
        "INSERT INTO runner_pool_repositories(pool_id,repository_id,created_at)
         VALUES ('legacy-pool',11,1)",
    )
    .execute(&database.pool)
    .await?;
    let mut pending_request = secondary_request.clone();
    pending_request.idempotency_key = "secondary-before-admission-revocation".to_owned();
    pending_request.workload_id = Uuid::new_v4().to_string().parse()?;
    let pending = service
        .submit_intent(&principal(), pending_request.clone())
        .await?;
    sqlx::query(
        "DELETE FROM runner_pool_repositories
          WHERE pool_id='legacy-pool' AND repository_id=11",
    )
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM fleet_operations WHERE id=?",
        )
        .bind(pending.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        Some("forbidden".to_owned())
    );
    assert!(matches!(
        service
            .load_operation(&principal(), pending.operation_id)
            .await,
        Err(FleetError::Forbidden)
    ));
    assert!(matches!(
        service.submit_intent(&principal(), pending_request).await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn bitbucket_connection_admin_and_pool_association_are_rechecked() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let bitbucket_profile = "40000000-0000-4000-8000-000000000002";
    let bitbucket_target = "30000000-0000-4000-8000-000000000002";
    sqlx::query(
        "INSERT INTO pool_execution_profiles
         (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,
          cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
         VALUES (?,'legacy-pool','Bitbucket persistent',1,'tart_vm','macos','arm64',
                 'persistent','runner:fixture',1000,1024,1073741824,1,1)",
    )
    .bind(bitbucket_profile)
    .execute(&database.pool)
    .await?;
    sqlx::query("INSERT INTO profile_ci_targets(profile_id,target_id) VALUES (?,?)")
        .bind(bitbucket_profile)
        .bind(bitbucket_target)
        .execute(&database.pool)
        .await?;
    let mut bitbucket_request = request("bitbucket-admin", &Uuid::new_v4().to_string())?;
    bitbucket_request.profile_id = bitbucket_profile.parse()?;
    bitbucket_request.target_id = bitbucket_target.parse()?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(&principal(), bitbucket_request.clone())
        .await?;
    assert_eq!(submission.state, SubmissionState::Queued);
    sqlx::query("DELETE FROM runner_pool_bitbucket_connections WHERE pool_id=?")
        .bind("legacy-pool")
        .execute(&database.pool)
        .await?;
    assert!(matches!(
        service
            .submit_intent(&principal(), bitbucket_request.clone())
            .await,
        Err(FleetError::Forbidden)
    ));
    assert!(matches!(
        service
            .load_operation(&principal(), submission.operation_id)
            .await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn bitbucket_read_admin_and_revocation_are_distinct_policy_states() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let bitbucket_profile = "40000000-0000-4000-8000-000000000002";
    let bitbucket_target = "30000000-0000-4000-8000-000000000002";
    sqlx::query(
        "INSERT INTO pool_execution_profiles
         (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,
          cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
         VALUES (?,'legacy-pool','Bitbucket permission matrix',1,'tart_vm','macos','arm64',
                 'persistent','runner:fixture',1000,1024,1073741824,1,1)",
    )
    .bind(bitbucket_profile)
    .execute(&database.pool)
    .await?;
    sqlx::query("INSERT INTO profile_ci_targets(profile_id,target_id) VALUES (?,?)")
        .bind(bitbucket_profile)
        .bind(bitbucket_target)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "INSERT INTO users
         (id,github_id,login,access_token,last_login_at,created_at,updated_at,role)
         VALUES ('bitbucket-reader',4567,'bitbucket-reader','sealed-fixture',1,1,1,'user')",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO user_installations(user_id,installation_id,permission,created_at)
         VALUES ('bitbucket-reader',1,'admin',1),('bitbucket-reader',2,'admin',1)",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO host_user_grants(host_id,user_id,permission,revision)
         VALUES (?, 'bitbucket-reader','operator',1)",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO bitbucket_user_grants(connection_id,user_id,permission,revision)
         VALUES ('legacy-bb','bitbucket-reader','read',1)",
    )
    .execute(&database.pool)
    .await?;
    let mut bitbucket_request = request_for(
        "bitbucket-read",
        &Uuid::new_v4().to_string(),
        "legacy-pool",
        bitbucket_profile,
        bitbucket_target,
    )?;
    bitbucket_request.kind = WorkloadKind::CiRunner;
    let reader = Principal::AuthenticatedUser {
        user_id: "bitbucket-reader".to_owned(),
    };
    let service = FleetService::new(database.pool.clone());
    assert!(matches!(
        service
            .submit_intent(&reader, bitbucket_request.clone())
            .await,
        Err(FleetError::Forbidden)
    ));
    sqlx::query(
        "UPDATE bitbucket_user_grants SET permission='admin' WHERE connection_id='legacy-bb' AND user_id='bitbucket-reader'",
    )
    .execute(&database.pool)
    .await?;
    let submission = service
        .submit_intent(&reader, bitbucket_request.clone())
        .await?;
    assert_eq!(submission.state, SubmissionState::Queued);
    sqlx::query(
        "UPDATE bitbucket_user_grants SET revoked_at=?
          WHERE connection_id='legacy-bb' AND user_id='bitbucket-reader'",
    )
    .bind(now_millis())
    .execute(&database.pool)
    .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM fleet_operations WHERE id=?",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        Some("forbidden".to_owned())
    );
    assert!(matches!(
        service
            .load_operation(&reader, submission.operation_id)
            .await,
        Err(FleetError::Forbidden)
    ));
    assert!(matches!(
        service.submit_intent(&reader, bitbucket_request).await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn terminal_and_cancelled_fix_history_remains_readable_but_new_work_is_rejected() -> Result<()>
{
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE agent_runs SET status='running' WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    let mut terminal_request = request("fix-history-terminal", &Uuid::new_v4().to_string())?;
    terminal_request.kind = WorkloadKind::FixSandbox;
    terminal_request.agent_run_id = Some("legacy-fix".to_owned());
    let terminal = service
        .submit_intent(&Principal::FixAgent, terminal_request.clone())
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id='legacy-fix'")
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE fleet_operations SET status='succeeded' WHERE id=?")
        .bind(terminal.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service
            .load_operation(&Principal::FixAgent, terminal.operation_id)
            .await?
            .status,
        "succeeded"
    );
    assert_eq!(
        service
            .submit_intent(&Principal::FixAgent, terminal_request.clone())
            .await?
            .state,
        SubmissionState::Replay
    );
    assert!(matches!(
        service
            .submit_intent(
                &Principal::FixAgent,
                SubmitIntent {
                    idempotency_key: "fix-history-terminal-new".to_owned(),
                    workload_id: Uuid::new_v4().to_string().parse()?,
                    ..terminal_request.clone()
                },
            )
            .await,
        Err(FleetError::Forbidden)
    ));
    sqlx::query(
        "INSERT INTO users
         (id,github_id,login,access_token,last_login_at,created_at,updated_at,role)
         VALUES ('other-fix-user',999,'other-fix-user','sealed-fixture',1,1,1,'admin')",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "INSERT INTO user_installations(user_id,installation_id,permission,created_at)
         VALUES ('other-fix-user',1,'admin',1)",
    )
    .execute(&database.pool)
    .await?;
    assert!(matches!(
        service
            .submit_intent(
                &Principal::AuthenticatedUser {
                    user_id: "other-fix-user".to_owned(),
                },
                SubmitIntent {
                    idempotency_key: "fix-history-unrelated".to_owned(),
                    workload_id: Uuid::new_v4().to_string().parse()?,
                    ..terminal_request.clone()
                },
            )
            .await,
        Err(FleetError::Forbidden)
    ));

    sqlx::query(
        "INSERT INTO agent_runs
         (id,job_id,run_id,repository_id,trigger,status,requested_by,created_at,updated_at)
         VALUES ('cancelled-fix',30,20,10,'manual','running','legacy-admin',1,1)",
    )
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_resource_domains
            SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000
          WHERE host_id=?",
    )
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    let mut cancelled_request = terminal_request;
    cancelled_request.idempotency_key = "fix-history-cancelled".to_owned();
    cancelled_request.workload_id = Uuid::new_v4().to_string().parse()?;
    cancelled_request.agent_run_id = Some("cancelled-fix".to_owned());
    let cancelled = service
        .submit_intent(&Principal::FixAgent, cancelled_request.clone())
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    sqlx::query("UPDATE agent_runs SET status='cancelled' WHERE id='cancelled-fix'")
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE fleet_operations SET status='cancelled' WHERE id=?")
        .bind(cancelled.operation_id.to_string())
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service
            .load_operation(&Principal::FixAgent, cancelled.operation_id)
            .await?
            .status,
        "cancelled"
    );
    assert_eq!(
        service
            .submit_intent(&Principal::FixAgent, cancelled_request.clone())
            .await?
            .state,
        SubmissionState::Replay
    );
    assert!(matches!(
        service
            .submit_intent(
                &Principal::FixAgent,
                SubmitIntent {
                    idempotency_key: "fix-history-cancelled-new".to_owned(),
                    workload_id: Uuid::new_v4().to_string().parse()?,
                    ..cancelled_request
                },
            )
            .await,
        Err(FleetError::Forbidden)
    ));
    database.close().await
}

#[tokio::test]
async fn stale_admission_selection_is_a_noop_after_admit_or_cancel() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request("stale-admit", &Uuid::new_v4().to_string())?,
        )
        .await?;
    let mut read_tx = database.pool.begin().await?;
    let stale = crate::fleet::store::intent_for_operation(
        &mut read_tx,
        &submission.operation_id.to_string(),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("missing intent"))?;
    read_tx.commit().await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    let mut stale_tx = database.pool.begin_with("BEGIN IMMEDIATE").await?;
    assert_eq!(
        admit_operation(&mut stale_tx, &Principal::Reconciler, &stale.id,).await?,
        AdmissionOutcome::Noop
    );
    stale_tx.commit().await?;
    let status = service
        .load_operation(&principal(), submission.operation_id)
        .await?;
    assert_eq!(status.status, "running");
    assert_eq!(status.reason_code, None);

    let cancelled = service
        .submit_intent(
            &principal(),
            request("stale-cancel", &Uuid::new_v4().to_string())?,
        )
        .await?;
    sqlx::query(
        "UPDATE fleet_operations SET status='cancelled',reason_code='manual_cancel' WHERE id=?",
    )
    .bind(cancelled.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE workload_intents SET status='cancelled',reason_code='manual_cancel' WHERE id=?",
    )
    .bind(cancelled.operation_id.to_string())
    .execute(&database.pool)
    .await?;
    let mut cancelled_tx = database.pool.begin_with("BEGIN IMMEDIATE").await?;
    assert_eq!(
        admit_operation(
            &mut cancelled_tx,
            &Principal::Reconciler,
            &cancelled.operation_id.to_string(),
        )
        .await?,
        AdmissionOutcome::Noop
    );
    cancelled_tx.commit().await?;
    let cancelled_status = service
        .load_operation(&principal(), cancelled.operation_id)
        .await?;
    assert_eq!(cancelled_status.status, "cancelled");
    assert_eq!(
        cancelled_status.reason_code.as_deref(),
        Some("manual_cancel")
    );
    database.close().await
}

#[tokio::test]
async fn successful_retry_clears_previous_queued_reason_from_both_rows() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE fleet_control_plane SET readiness='paused'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    let submission = service
        .submit_intent(
            &principal(),
            request("retry-reason", &Uuid::new_v4().to_string())?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    let reason = service
        .load_operation(&principal(), submission.operation_id)
        .await?;
    assert_eq!(
        reason.reason_code.as_deref(),
        Some("control_plane_not_ready")
    );
    sqlx::query("UPDATE fleet_control_plane SET readiness='active'")
        .execute(&database.pool)
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    let success = service
        .load_operation(&principal(), submission.operation_id)
        .await?;
    assert_eq!(success.status, "running");
    assert_eq!(success.reason_code, None);
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason_code FROM workload_intents WHERE id=?",
        )
        .bind(submission.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?,
        None
    );
    database.close().await
}

/// A job either Linux platform could run goes to the one with the most room
/// on its machines, not simply the first, and a full machine doesn't count.
#[tokio::test]
async fn jobs_any_platform_can_run_go_where_machines_have_room() -> Result<()> {
    use crate::fleet::{Architecture, targets};
    let database = Database::ready().await?;
    configure_default(&database).await?;
    configure_host(&database, WINDOWS_HOST, TARGET).await?;
    // The pool's second platform, Linux x64, runs on the Windows machine's
    // Linux VM; the first, Linux arm64, on the Mac's Docker VM, where the
    // fixture's placed runner holds 1000 of its 2000 millicores.
    sqlx::raw_sql(
        "INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,all_authorized_hosts,created_at,updated_at)
           VALUES ('40000000-0000-4000-8000-000000000002','legacy-pool','Docker x64',1,'docker','linux','x64','ephemeral','runner:fixture',1000,1024,1073741824,1,2,2);
         INSERT INTO profile_ci_targets (profile_id,target_id)
           VALUES ('40000000-0000-4000-8000-000000000002','30000000-0000-4000-8000-000000000001');
         UPDATE runner_pools SET autoscaling_enabled=1,paused=0 WHERE id='legacy-pool';
         UPDATE workload_intents SET status='admitted';
         INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES (80,10,'CI',8,'push','queued','abc','https://github.com/octo-org/gridops/actions/runs/80',1,1,1,1);
         INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES (800,80,'build','queued','[\"self-hosted\",\"linux\"]','https://github.com/octo-org/gridops/actions/runs/80/job/800',1,1);",
    )
    .execute(&database.pool)
    .await?;
    let profiles = targets::pool_profiles(&database.pool, "legacy-pool").await?;
    let configured = ["self-hosted".to_owned()];
    let set_cpu = |domain: &'static str, cpu: i64| {
        let pool = database.pool.clone();
        async move {
            sqlx::query("UPDATE host_resource_domains SET cpu_millis=? WHERE id=?")
                .bind(cpu)
                .bind(domain)
                .execute(&pool)
                .await
        }
    };
    let choose = || async {
        anyhow::Ok(
            targets::choose_platform(&database.pool, "legacy-pool", &configured, 1, &profiles)
                .await?
                .map(|(profile, behind)| (profile.input.architecture, behind)),
        )
    };
    let (mac_vm, windows_vm) = (
        "12000000-0000-4000-8000-000000000001",
        "22000000-0000-4000-8000-000000000001",
    );

    // Room for one runner on the Mac and two on Windows: the job goes to x64,
    // though arm64 is the pool's first platform.
    assert_eq!(choose().await?, Some((Architecture::X64, true)));
    // Once its runner starts on Windows, the job stays counted there though
    // both machines now have equal room, so no second runner starts for it.
    sqlx::raw_sql(
        "INSERT INTO runners (id,pool_id,target_repository_id,name,provider,status,created_at,updated_at)
           VALUES ('runner-x64','legacy-pool',10,'runner-x64','docker','starting',3,3);
         INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
           VALUES ('intent-x64','submit_workload','autoscaler','legacy-pool','op-x64','hash','succeeded',3,3);
         INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,agent_run_id,expected_profile_revision,status,created_at,updated_at)
           VALUES ('intent-x64','runner-x64',1,'ci_runner','legacy-pool','40000000-0000-4000-8000-000000000002','30000000-0000-4000-8000-000000000001',NULL,1,'admitted',3,3);",
    )
    .execute(&database.pool)
    .await?;
    set_cpu(windows_vm, 1000).await?;
    assert_eq!(choose().await?.map(|(_, behind)| behind), Some(false));
    sqlx::raw_sql(
        "DELETE FROM workload_intents WHERE id='intent-x64';
         DELETE FROM fleet_operations WHERE id='intent-x64';
         DELETE FROM runners WHERE id='runner-x64';",
    )
    .execute(&database.pool)
    .await?;
    // A full Windows machine doesn't count; the Mac still has room.
    set_cpu(windows_vm, 500).await?;
    assert_eq!(choose().await?, Some((Architecture::Arm64, true)));
    // With no room anywhere, the first platform with a machine waits for it.
    set_cpu(mac_vm, 1000).await?;
    assert_eq!(choose().await?, Some((Architecture::Arm64, true)));
    database.close().await
}

/// #137 A-1: a GitLab target is stored once by `ensure_target` and loads back
/// into the same `CiTarget`, which is what `PrepareEnvironment.target` carries.
#[tokio::test]
async fn gitlab_targets_are_stored_once_and_load_back_unchanged() -> Result<()> {
    use crate::fleet::{
        ExternalId,
        domain::{BitbucketConnectionId, GitlabConnectionId, NonNilTargetUuid},
        targets::ensure_target,
    };
    let database = Database::ready().await?;
    sqlx::query(
        "INSERT INTO gitlab_connections (id,name,base_url,scope_kind,scope_id,scope_path,access_token_key,webhook_secret_key,created_at,updated_at)
         VALUES ('gl-conn','GitLab','https://gitlab.example.com','group',7,'acme','gl-token-key','gl-webhook-key',1,1)",
    )
    .execute(&database.pool)
    .await?;
    let connection = GitlabConnectionId::new("gl-conn")?;
    for (target, kind, key, project, group) in [
        (
            CiTarget::GitlabProject {
                connection_id: connection.clone(),
                project_id: ExternalId::new(42)?,
            },
            "gitlab_project",
            "gitlab:project:gl-conn:42",
            Some(42),
            None,
        ),
        (
            CiTarget::GitlabGroup {
                connection_id: connection.clone(),
                group_id: ExternalId::new(7)?,
            },
            "gitlab_group",
            "gitlab:group:gl-conn:7",
            None,
            Some(7),
        ),
    ] {
        let id = ensure_target(&database.pool, &target).await?;
        assert_eq!(Uuid::parse_str(&id)?.get_version_num(), 4, "{kind} id");
        assert_eq!(
            ensure_target(&database.pool, &target).await?,
            id,
            "a second {kind} call returns the first id"
        );
        let row = sqlx::query(
            "SELECT kind,canonical_key,gitlab_connection_id,gitlab_project_id,gitlab_group_id,
                    installation_id IS NULL AND repository_id IS NULL AND organization_id IS NULL
                    AND bitbucket_connection_id IS NULL AND workspace_uuid IS NULL
                    AND repository_uuid IS NULL AS others_null,
                    (SELECT COUNT(*) FROM fleet_ci_targets WHERE canonical_key=t.canonical_key) AS copies
               FROM fleet_ci_targets t WHERE id=?",
        )
        .bind(&id)
        .fetch_one(&database.pool)
        .await?;
        assert_eq!(row.get::<String, _>("kind"), kind);
        assert_eq!(row.get::<String, _>("canonical_key"), key);
        assert_eq!(row.get::<String, _>("gitlab_connection_id"), "gl-conn");
        assert_eq!(row.get::<Option<i64>, _>("gitlab_project_id"), project);
        assert_eq!(row.get::<Option<i64>, _>("gitlab_group_id"), group);
        assert!(
            row.get::<bool, _>("others_null"),
            "{kind} sets no GitHub or Bitbucket column"
        );
        assert_eq!(row.get::<i64, _>("copies"), 1, "{kind} stored once");
        let mut tx = database.pool.begin().await?;
        let loaded = super::target_from_db(&mut tx, &id).await?;
        tx.rollback().await?;
        assert_eq!(loaded, target);
    }
    // Bitbucket is still refused with today's error, and writes nothing.
    let count = || sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM fleet_ci_targets");
    let before = count().fetch_one(&database.pool).await?;
    let workspace =
        NonNilTargetUuid::new(Uuid::parse_str("22222222-2222-4222-8222-222222222222")?)?;
    for target in [
        CiTarget::BitbucketWorkspace {
            connection_id: BitbucketConnectionId::new("legacy-bb")?,
            workspace_uuid: workspace,
        },
        CiTarget::BitbucketRepository {
            connection_id: BitbucketConnectionId::new("legacy-bb")?,
            workspace_uuid: workspace,
            repository_uuid: NonNilTargetUuid::new(Uuid::parse_str(
                "33333333-3333-4333-8333-333333333333",
            )?)?,
        },
    ] {
        let refused = ensure_target(&database.pool, &target).await;
        assert!(
            matches!(
                refused,
                Err(FleetError::InvalidRequest("only GitHub targets are synced"))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(count().fetch_one(&database.pool).await?, before);
    database.close().await
}

/// Four GitLab connections, two of them members of `legacy-pool` (a project
/// and a group) and two of no pool, and each connection's own target (the
/// project or group it is scoped to): `(linked, unlinked)` target ids.
async fn gitlab_targets_for_legacy_pool(database: &Database) -> Result<(Vec<String>, Vec<String>)> {
    use crate::fleet::{ExternalId, domain::GitlabConnectionId, targets::ensure_target};
    sqlx::raw_sql(
        "INSERT INTO gitlab_connections (id,name,base_url,scope_kind,scope_id,scope_path,access_token_key,webhook_secret_key,created_at,updated_at)
           VALUES ('gl-linked-project','Linked project','https://gitlab.example.com','project',42,'acme/api','k1','w1',1,1),
                  ('gl-linked-group','Linked group','https://gitlab.example.com','group',7,'acme','k2','w2',2,2),
                  ('gl-unlinked-project','Unlinked project','https://gitlab.example.com','project',43,'other/api','k3','w3',3,3),
                  ('gl-unlinked-group','Unlinked group','https://gitlab.example.com','group',8,'other','k4','w4',4,4);
         INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at)
           VALUES ('legacy-pool','gl-linked-project',1),('legacy-pool','gl-linked-group',2);",
    )
    .execute(&database.pool)
    .await?;
    let project = |connection: &str, id: u64| -> Result<CiTarget> {
        Ok(CiTarget::GitlabProject {
            connection_id: GitlabConnectionId::new(connection)?,
            project_id: ExternalId::new(id)?,
        })
    };
    let group = |connection: &str, id: u64| -> Result<CiTarget> {
        Ok(CiTarget::GitlabGroup {
            connection_id: GitlabConnectionId::new(connection)?,
            group_id: ExternalId::new(id)?,
        })
    };
    let mut linked = Vec::new();
    for target in [
        project("gl-linked-project", 42)?,
        group("gl-linked-group", 7)?,
    ] {
        linked.push(ensure_target(&database.pool, &target).await?);
    }
    let mut unlinked = Vec::new();
    for target in [
        project("gl-unlinked-project", 43)?,
        group("gl-unlinked-group", 8)?,
    ] {
        unlinked.push(ensure_target(&database.pool, &target).await?);
    }
    Ok((linked, unlinked))
}

/// #139 D11: a GitLab target is valid for a pool exactly when the pool has a
/// `runner_pool_gitlab_connections` row for the target's connection. Today
/// every GitLab target falls through to `_ => false`.
#[tokio::test]
async fn gitlab_targets_are_valid_only_for_pools_linked_to_their_connection() -> Result<()> {
    use crate::fleet::service::ensure_target_identity_for_pool;
    let database = Database::ready().await?;
    let (linked, unlinked) = gitlab_targets_for_legacy_pool(&database).await?;
    for target in &linked {
        let mut tx = database.pool.begin().await?;
        let decision = ensure_target_identity_for_pool(&mut tx, "legacy-pool", target).await;
        tx.rollback().await?;
        assert!(
            decision.is_ok(),
            "target {target} of the pool's own connection: {decision:?}"
        );
    }
    for target in &unlinked {
        let mut tx = database.pool.begin().await?;
        let decision = ensure_target_identity_for_pool(&mut tx, "legacy-pool", target).await;
        tx.rollback().await?;
        assert!(
            matches!(decision, Err(FleetError::Forbidden)),
            "target {target} of a connection the pool lacks: {decision:?}"
        );
    }
    // The membership is what makes it valid: removed, the target is refused.
    sqlx::query("DELETE FROM runner_pool_gitlab_connections WHERE pool_id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    let mut tx = database.pool.begin().await?;
    let decision = ensure_target_identity_for_pool(&mut tx, "legacy-pool", &linked[0]).await;
    tx.rollback().await?;
    assert!(
        matches!(decision, Err(FleetError::Forbidden)),
        "{decision:?}"
    );
    database.close().await
}

/// #139 D11: `link_pool_target` links a GitLab target to the pool's live
/// platforms only when the pool is linked to the target's connection. Today
/// it links GitHub repository targets only.
#[tokio::test]
async fn link_pool_target_links_a_gitlab_target_only_for_a_pool_of_its_connection() -> Result<()> {
    use crate::fleet::targets::link_pool_target;
    let database = Database::ready().await?;
    let (linked, unlinked) = gitlab_targets_for_legacy_pool(&database).await?;
    let links = |target: &str| {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM profile_ci_targets
              WHERE profile_id=? AND target_id=? AND enabled=1 AND revoked_at IS NULL",
        )
        .bind(PROFILE)
        .bind(target.to_owned())
    };
    for target in linked.iter().chain(&unlinked) {
        link_pool_target(&database.pool, "legacy-pool", target).await?;
    }
    for target in &linked {
        assert_eq!(
            links(target).fetch_one(&database.pool).await?,
            1,
            "{target} of the pool's own connection is linked to its platform"
        );
    }
    for target in &unlinked {
        assert_eq!(
            links(target).fetch_one(&database.pool).await?,
            0,
            "{target} of a connection the pool lacks is not linked"
        );
    }
    // Linking again changes nothing.
    link_pool_target(&database.pool, "legacy-pool", &linked[0]).await?;
    assert_eq!(links(&linked[0]).fetch_one(&database.pool).await?, 1);
    database.close().await
}

/// #183 decision 6: a retired GitLab target (`retired_at` set and its
/// connection dropped, decision 1) is unknown to new work. Its pool's target
/// identity check, which submit, the admission re-checks and operation access
/// all go through, answers `NotFound` even though the pool still lists the
/// connection, and `link_pool_target` does not link it. The pool's other
/// GitLab target stays valid.
#[tokio::test]
async fn a_retired_gitlab_target_is_not_valid_for_its_pool_and_is_never_linked() -> Result<()> {
    use crate::fleet::{service::ensure_target_identity_for_pool, targets::link_pool_target};
    let database = Database::ready().await?;
    let (linked, _) = gitlab_targets_for_legacy_pool(&database).await?;
    let (retired, live) = (&linked[0], &linked[1]);
    sqlx::query("UPDATE fleet_ci_targets SET retired_at=10,gitlab_connection_id=NULL WHERE id=?")
        .bind(retired)
        .execute(&database.pool)
        .await
        .map_err(|error| anyhow::anyhow!("0048 lets a GitLab target retire: {error}"))?;

    let mut tx = database.pool.begin().await?;
    let decision = ensure_target_identity_for_pool(&mut tx, "legacy-pool", retired).await;
    tx.rollback().await?;
    assert!(
        matches!(decision, Err(FleetError::NotFound)),
        "a retired target is not found for new work: {decision:?}"
    );
    let mut tx = database.pool.begin().await?;
    let decision = ensure_target_identity_for_pool(&mut tx, "legacy-pool", live).await;
    tx.rollback().await?;
    assert!(
        decision.is_ok(),
        "the live target stays valid: {decision:?}"
    );

    link_pool_target(&database.pool, "legacy-pool", retired).await?;
    let links: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM profile_ci_targets WHERE target_id=? AND enabled=1 AND revoked_at IS NULL",
    )
    .bind(retired)
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(links, 0, "a retired target is never linked to a platform");
    database.close().await
}

// ---------------------------------------------------------------------------
// #316: a machine holds work authority while a placement on it is uncertain,
// so the commands that settle the placement reach it, but it takes no new
// work until the placement settles.
// ---------------------------------------------------------------------------

/// The fixture's placement on `HOST`, holding half its Docker VM.
const FIXTURE_PLACEMENT: &str = "60000000-0000-4000-8000-000000000001";

/// The default machine, with work authority and a complete inventory, and
/// the fixture's placement on it uncertain: the 2B state of #316's brief.
async fn machine_with_uncertain_placement(database: &Database) -> Result<()> {
    configure_default(database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=5 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(FIXTURE_PLACEMENT)
        .execute(&database.pool)
        .await?;
    Ok(())
}

/// What the agent's `Cleaned` answer does to the fixture's placement
/// (`commands::release`): absence proven, capacity released, cleaned.
async fn settle_fixture_placement(database: &Database) -> Result<()> {
    let now = now_millis();
    sqlx::query(
        "UPDATE workload_placements
            SET local_absence_proven_at=?,delayed_starts_excluded_at=?,state='cleaned',updated_at=?
          WHERE id=?",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(FIXTURE_PLACEMENT)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=?,updated_at=?
          WHERE placement_id=?",
    )
    .bind(now)
    .bind(now)
    .bind(FIXTURE_PLACEMENT)
    .execute(&database.pool)
    .await?;
    Ok(())
}

/// Brief AC3 (admission and the scaler's machine checks) and AC4: a machine
/// that holds work authority while a placement on it is uncertain is no
/// machine for new work. Admission places nothing on it and says why; the
/// scaler sees no machine ready or available. The moment the placement
/// settles, with no heartbeat or other wait in between, it is all three.
#[tokio::test]
async fn a_machine_with_an_uncertain_placement_takes_no_new_work_until_it_settles() -> Result<()> {
    let database = Database::ready().await?;
    machine_with_uncertain_placement(&database).await?;
    let authority: Option<i64> =
        sqlx::query_scalar("SELECT authority_expires_at FROM fleet_hosts WHERE id=?")
            .bind(HOST)
            .fetch_one(&database.pool)
            .await?;
    assert!(authority.is_some_and(|expires| expires > now_millis()));

    assert!(
        !crate::fleet::targets::machine_available(&database.pool, PROFILE).await?,
        "no machine is available for new runners"
    );
    assert!(
        !crate::fleet::targets::machine_ready(&database.pool, "legacy-pool", PROFILE).await?,
        "no machine is ready for the pool's next runner"
    );
    let service = FleetService::new(database.pool.clone());
    let submitted = service
        .submit_intent(
            &principal(),
            request("uncertain-held", "52000000-0000-4000-8000-000000000316")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        0
    );
    let reason: Option<String> =
        sqlx::query_scalar("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(submitted.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?;
    assert_eq!(
        reason.as_deref(),
        Some("uncertain_placements"),
        "an operator reads that uncertain placements hold the machine, not that it is offline"
    );

    settle_fixture_placement(&database).await?;
    assert!(crate::fleet::targets::machine_available(&database.pool, PROFILE).await?);
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    database.close().await
}

/// Brief AC3 (the start issue; handoff-A ruling 14): a placement admitted
/// before another on its machine became uncertain gets no start, neither
/// through the reconciler's pre-check nor through `issue_command` itself,
/// which a start racing the placement going uncertain would reach. The
/// uncertain placement's own cleanup is still issued: the authority is
/// there to settle it.
#[tokio::test]
async fn no_start_is_issued_to_a_machine_with_an_uncertain_placement() -> Result<()> {
    use crate::fleet::{
        ids::{BootstrapReference, PlacementId, PreparedEnvironmentId, UpstreamText},
        placement,
        protocol::agent::{LocalResourceIdentity, StartRunner},
    };

    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=5 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    let submitted = service
        .submit_intent(
            &principal(),
            request("uncertain-start", "52000000-0000-4000-8000-000000000317")?,
        )
        .await?;
    assert_eq!(
        service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?
            .admitted,
        1
    );
    let admitted: PlacementId =
        sqlx::query_scalar::<_, String>("SELECT id FROM workload_placements WHERE intent_id=?")
            .bind(submitted.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?
            .parse()?;
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(FIXTURE_PLACEMENT)
        .execute(&database.pool)
        .await?;

    assert!(
        !placement::host_has_authority(&database.pool, admitted).await?,
        "the reconciler's pre-check stops the start before it registers a runner"
    );
    let prepare = placement::prepared_with(&database.pool, admitted)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the admitted placement's prepare"))?;
    let start = AgentOperation::StartRunner(StartRunner {
        prepared_environment_id: PreparedEnvironmentId::try_new(Uuid::new_v4())?,
        execution_profile_id: prepare.execution_profile_id,
        profile_revision: prepare.profile_revision,
        bootstrap_reference: BootstrapReference::try_new(Uuid::new_v4())?,
        bootstrap_expires_at: WireTimestamp::from_millis(now_millis() + 60_000)?,
        resource_request: prepare.resource_request,
        allocation_ids: prepare.allocation_ids,
    });
    // The answer's type changes in #316; what was inserted is what counts.
    let _ = placement::issue_command(
        &database.pool,
        admitted,
        start,
        &format!("start:{admitted}"),
        60_000,
    )
    .await?;
    let commands = |placement: String, kind: &'static str| {
        let pool = database.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM host_commands WHERE placement_id=? AND kind=?",
            )
            .bind(placement)
            .bind(kind)
            .fetch_one(&pool)
            .await
        }
    };
    assert_eq!(
        commands(admitted.to_string(), "start_runner").await?,
        0,
        "no start is issued while a placement on the machine is uncertain"
    );

    let _ = placement::issue_command(
        &database.pool,
        FIXTURE_PLACEMENT.parse()?,
        AgentOperation::Cleanup {
            expected_resource: LocalResourceIdentity::Docker {
                object_id: UpstreamText::new("fixture-container")?,
            },
        },
        "cleanup:fixture",
        55_000,
    )
    .await?;
    assert_eq!(
        commands(FIXTURE_PLACEMENT.to_owned(), "cleanup").await?,
        1,
        "the uncertain placement's cleanup is issued"
    );
    database.close().await
}

/// #331 (handoff-A rulings 1 and 3): a cleanup by placement reaches only an
/// agent whose handshake declared that it cleans by placement. An older
/// agent's protocol types refuse unknown fields, so it must never receive
/// one: `issue_command` refuses it in its own transaction, which a newer
/// agent replaced by an older one between the reconciler's check and the
/// seal can't race, and counts the refusal like any other. To an agent that
/// declared it, the cleanup is issued, stored as a `cleanup`, and it reaches
/// a placement on an earlier epoch of its machine, as a cleanup does.
#[tokio::test]
async fn a_cleanup_by_placement_is_issued_only_to_an_agent_that_declared_it() -> Result<()> {
    use crate::fleet::{
        ids::PlacementId,
        placement::{self, IssuedCommand},
    };

    let database = Database::ready().await?;
    machine_with_uncertain_placement(&database).await?;
    let placement: PlacementId = FIXTURE_PLACEMENT.parse()?;
    let by_placement = || {
        serde_json::from_value::<AgentOperation>(serde_json::json!({"kind":"cleanup_placement"}))
    };
    let cleanups = || {
        let pool = database.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT json_extract(payload_json,'$.operation') FROM host_commands
                  WHERE placement_id=? AND kind='cleanup' ORDER BY cursor",
            )
            .bind(FIXTURE_PLACEMENT)
            .fetch_all(&pool)
            .await
        }
    };
    let refused = || {
        let pool = database.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT refused_command_count FROM fleet_hosts WHERE id=?")
                .bind(HOST)
                .fetch_one(&pool)
                .await
        }
    };

    // The machine's agent did not declare it.
    let answer = placement::issue_command(
        &database.pool,
        placement,
        by_placement()?,
        "cleanup:older-agent",
        55_000,
    )
    .await?;
    assert!(
        matches!(answer, IssuedCommand::Refused(_)),
        "an older agent is never sent a cleanup by placement: {answer:?}"
    );
    assert!(cleanups().await?.is_empty());
    assert_eq!(refused().await?, 1, "the refusal is counted");

    // Its agent declared it.
    sqlx::query("UPDATE fleet_hosts SET cleans_by_placement=1 WHERE id=?")
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let answer = placement::issue_command(
        &database.pool,
        placement,
        by_placement()?,
        "cleanup:by-placement",
        55_000,
    )
    .await?;
    assert!(answer.issued().is_some(), "{answer:?}");
    assert_eq!(cleanups().await?, [r#"{"kind":"cleanup_placement"}"#]);

    // The machine was recovered since: the placement is on its old epoch.
    sqlx::query("UPDATE fleet_hosts SET epoch=epoch+1 WHERE id=?")
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let answer = placement::issue_command(
        &database.pool,
        placement,
        by_placement()?,
        "cleanup:old-epoch",
        55_000,
    )
    .await?;
    assert!(
        answer.issued().is_some(),
        "a cleanup by placement reaches a placement on an earlier epoch: {answer:?}"
    );
    assert_eq!(cleanups().await?.len(), 2);
    assert_eq!(refused().await?, 1);
    database.close().await
}

/// A placement has one open cleanup at a time. The reconciler asks for it on
/// every pass and gives it the clock's minute as its key, so a cleanup that was
/// still waiting for its machine when the minute changed was sent a second time.
/// The next one is issued once the first is settled, past its deadline or too late
/// to be handed out, or when the machine's authority has changed, since the agent
/// refuses the first one then.
#[tokio::test]
async fn a_cleanup_is_not_issued_again_while_one_is_open() -> Result<()> {
    use crate::fleet::{
        ids::{PlacementId, UpstreamText},
        placement::{self, IssuedCommand},
        protocol::agent::LocalResourceIdentity,
    };

    let database = Database::ready().await?;
    machine_with_uncertain_placement(&database).await?;
    sqlx::query("UPDATE fleet_hosts SET cleans_by_placement=1 WHERE id=?")
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let placement: PlacementId = FIXTURE_PLACEMENT.parse()?;
    let known = AgentOperation::Cleanup {
        expected_resource: LocalResourceIdentity::Docker {
            object_id: UpstreamText::new("fixture-container")?,
        },
    };
    let by_placement = AgentOperation::CleanupPlacement;
    // Each with a key of its own, as in another minute.
    let minute = std::sync::atomic::AtomicU32::new(0);
    let ask = |operation: &AgentOperation, ttl_ms: i64| {
        let (pool, operation) = (database.pool.clone(), operation.clone());
        let minute = minute.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        async move {
            let key = format!("cleanup:minute-{minute}");
            placement::issue_command(&pool, placement, operation, &key, ttl_ms).await
        }
    };
    let set_state = |state: &'static str| {
        let pool = database.pool.clone();
        async move {
            sqlx::query(
                "UPDATE host_commands SET state=? WHERE cursor=
                   (SELECT MAX(cursor) FROM host_commands WHERE placement_id=? AND kind='cleanup')",
            )
            .bind(state)
            .bind(FIXTURE_PLACEMENT)
            .execute(&pool)
            .await
        }
    };

    assert!(ask(&known, 55_000).await?.issued().is_some());
    for state in ["pending", "delivered", "accepted", "running"] {
        set_state(state).await?;
        for operation in [&known, &by_placement] {
            assert_eq!(
                ask(operation, 55_000).await?,
                IssuedCommand::Duplicate,
                "the first cleanup is {state}"
            );
        }
    }

    // Settled without the runner gone: asked again, here by the placement.
    set_state("failed").await?;
    assert!(ask(&by_placement, 55_000).await?.issued().is_some());
    assert_eq!(ask(&known, 55_000).await?, IssuedCommand::Duplicate);

    // With under five seconds left it still runs if it was handed out, and never
    // will be if it was not.
    set_state("cancelled").await?;
    assert!(ask(&known, 4_000).await?.issued().is_some());
    set_state("delivered").await?;
    assert_eq!(ask(&known, 55_000).await?, IssuedCommand::Duplicate);
    set_state("pending").await?;
    assert!(ask(&known, 1).await?.issued().is_some());

    // Handed out, and past its deadline.
    set_state("delivered").await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(ask(&known, 55_000).await?.issued().is_some());

    // The machine's authority changed, in each of its parts. With the new epoch the
    // placement is one from an earlier epoch (#316), and it too has one at a time.
    for change in [
        "agent_session_id='6f1c1f0e-7f0b-4a55-9d0f-0c6f3b1f4a01'",
        "epoch=epoch+1",
        "authority_incarnation='6f1c1f0e-7f0b-4a55-9d0f-0c6f3b1f4a02'",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE fleet_hosts SET {change} WHERE id=?"
        )))
        .bind(HOST)
        .execute(&database.pool)
        .await?;
        assert!(
            ask(&known, 55_000).await?.issued().is_some(),
            "after {change}"
        );
        assert_eq!(
            ask(&known, 55_000).await?,
            IssuedCommand::Duplicate,
            "after {change}"
        );
    }
    database.close().await
}

/// Saves `legacy-pool` as a client would, with its in-memory `/tmp` on or off and the size in MiB
/// when the client sends one (#502). Returns the profile's revision.
async fn save_in_memory_tmp(
    database: &Database,
    memory_mib: u32,
    on: bool,
    size: Option<u32>,
) -> Result<u64> {
    let mut settings = serde_json::json!({
        "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": memory_mib, "diskBytes": 0,
        "inMemoryTmp": on,
        "platforms": [{
            "id": PROFILE, "runtimeKind": "docker", "executionOs": "linux",
            "architecture": "arm64", "image": "runner:fixture",
        }],
    });
    if let Some(size) = size {
        settings["inMemoryTmpMib"] = size.into();
    }
    let settings = serde_json::from_value(settings)?;
    crate::fleet::targets::save_pool_fleet(&database.pool, "legacy-pool", &settings).await?;
    // The save links the pool's own repositories, which the fixture's target is not one of.
    sqlx::query("UPDATE profile_ci_targets SET enabled=1 WHERE profile_id=? AND target_id=?")
        .bind(PROFILE)
        .bind(TARGET)
        .execute(&database.pool)
        .await?;
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM pool_execution_profiles WHERE id=?")
            .bind(PROFILE)
            .fetch_one(&database.pool)
            .await?;
    Ok(u64::try_from(revision)?)
}

/// #394: a pool's in-memory `/tmp` goes only to an agent whose backend declared that it can keep
/// one. An older agent refuses a command with a field it doesn't know, so its runner is admitted
/// all the same and its command has no trace of the setting. With the pool's option off, no agent
/// gets it. What the placement records is what was sent. The size is the pool's own (#502), 1024
/// when it never set one, and is what the runner's memory must have room for: 512 fits a runner
/// that 1024 would not.
#[tokio::test]
async fn an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=10 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=100000,memory_mib=100000")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    for (n, memory_mib, on, size, declared, sent) in [
        (1, 4096, true, None, false, None),
        (2, 4096, true, None, true, Some(1024)),
        (3, 4096, false, None, true, None),
        (4, 4096, true, Some(2048), true, Some(2048)),
        (5, 1024, true, Some(512), true, Some(512)),
    ] {
        let case = format!("option on: {on}, size saved: {size:?}, agent declared it: {declared}");
        let revision = save_in_memory_tmp(&database, memory_mib, on, size)
            .await
            .with_context(|| case.clone())?;
        sqlx::query(if declared {
            "UPDATE host_backends SET capabilities_json=json_set(capabilities_json,'$.in_memory_tmp',json('true')) WHERE id=?"
        } else {
            "UPDATE host_backends SET capabilities_json=json_remove(capabilities_json,'$.in_memory_tmp') WHERE id=?"
        })
        .bind(BACKEND)
        .execute(&database.pool)
        .await?;

        let mut wanted = request(
            &format!("in-memory-tmp-{n}"),
            &format!("52000000-0000-4000-8000-00000000039{n}"),
        )?;
        wanted.expected_profile_revision = Some(revision);
        let submitted = service.submit_intent(&principal(), wanted).await?;
        let report = service
            .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
            .await?;
        assert_eq!(report.admitted, 1, "{case}: {report:?}");
        let (payload, snapshot): (String, String) = sqlx::query_as(
            "SELECT c.payload_json,p.config_snapshot_json FROM host_commands c
               JOIN workload_placements p ON p.id=c.placement_id WHERE c.operation_id=?",
        )
        .bind(submitted.operation_id.to_string())
        .fetch_one(&database.pool)
        .await?;
        let payload: serde_json::Value = serde_json::from_str(&payload)?;
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot)?;
        let configuration = &payload["operation"]["configuration"];
        assert_eq!(
            configuration.get("in_memory_tmp_mib"),
            sent.map(serde_json::Value::from).as_ref(),
            "{case}: {configuration}"
        );
        assert_eq!(&snapshot["config"], configuration, "{case}");
    }
    database.close().await
}

/// #394: a save refuses an in-memory `/tmp` the pool's memory has no room for, but a profile
/// changed behind it (by hand in the database) can still hold one. Its command would fail its own
/// shape check when sealed, which would fail the whole scheduling slice, every pool's work with it.
/// The pool's work waits with `invalid_profile` instead.
#[tokio::test]
async fn an_in_memory_tmp_with_no_room_left_waits_instead_of_failing_the_slice() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query(
        "UPDATE pool_execution_profiles
            SET config_json='{\"in_memory_tmp\":true}',memory_mib=1024
          WHERE id=?",
    )
    .bind(PROFILE)
    .execute(&database.pool)
    .await?;
    sqlx::query(
        "UPDATE host_backends SET capabilities_json=json_set(capabilities_json,'$.in_memory_tmp',json('true')) WHERE id=?",
    )
    .bind(BACKEND)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    let submitted = service
        .submit_intent(
            &principal(),
            request("tmp-no-room", "52000000-0000-4000-8000-000000000394")?,
        )
        .await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0, "{report:?}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(submitted.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "invalid_profile"
    );
    database.close().await
}

/// #502: what must fit is the pool's own size. The memory a profile changed by hand is left with
/// has room for 1024 MiB but not for the 2048 the pool set, so its work waits too.
#[tokio::test]
async fn an_in_memory_tmp_size_with_no_room_left_waits_instead_of_failing_the_slice() -> Result<()>
{
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let revision = save_in_memory_tmp(&database, 4096, true, Some(2048))
        .await
        .context("a pool can't set the size")?;
    sqlx::query("UPDATE pool_execution_profiles SET memory_mib=2048 WHERE id=?")
        .bind(PROFILE)
        .execute(&database.pool)
        .await?;
    sqlx::query(
        "UPDATE host_backends SET capabilities_json=json_set(capabilities_json,'$.in_memory_tmp',json('true')) WHERE id=?",
    )
    .bind(BACKEND)
    .execute(&database.pool)
    .await?;
    let service = FleetService::new(database.pool.clone());
    let mut wanted = request("tmp-size-no-room", "52000000-0000-4000-8000-000000000502")?;
    wanted.expected_profile_revision = Some(revision);
    let submitted = service.submit_intent(&principal(), wanted).await?;
    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(10)?)
        .await?;
    assert_eq!(report.admitted, 0, "{report:?}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(submitted.operation_id.to_string())
            .fetch_one(&database.pool)
            .await?,
        "invalid_profile"
    );
    database.close().await
}

/// The capacity count admission runs inside its write transaction walks only the partial indexes
/// of unsettled placements and held allocations (migration 0059) and looks each intent up by its
/// key, never walking a pool's intents: walking them held the write lock long enough to time out
/// the API's writes (503), first as a scan and then through `workload_intents_pool_kind_idx`.
#[tokio::test]
async fn the_capacity_count_walks_only_unsettled_placements_and_held_allocations() -> Result<()> {
    let database = Database::ready().await?;
    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        super::MANAGED_RUNNER_COUNT
    )))
    .bind("pool")
    .fetch_all(&database.pool)
    .await?
    .iter()
    .map(|row| row.get::<String, _>("detail"))
    .collect();
    database.close().await?;
    for step in &plan {
        assert!(
            !step.starts_with("SCAN")
                || step.contains("workload_placements_unsettled_idx")
                || step.contains("capacity_allocations_held_idx")
                || step == "SCAN CONSTANT ROW",
            "only the partial indexes of unsettled placements and held allocations are walked: {plan:?}"
        );
        assert!(
            !step.contains("workload_intents_pool_kind_idx"),
            "a pool's intents are never walked, only looked up by key: {plan:?}"
        );
    }
    assert!(
        plan.iter()
            .any(|step| step.contains("SCAN p USING INDEX workload_placements_unsettled_idx")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|step| step.contains("SCAN a USING INDEX capacity_allocations_held_idx")),
        "{plan:?}"
    );
    Ok(())
}

/// The count before migration 0059, kept to check the rewrite counts the same placements.
const MANAGED_RUNNER_COUNT_BEFORE_0059: &str = "SELECT COUNT(*) FROM workload_placements p
      JOIN workload_intents i ON i.id=p.intent_id
     WHERE i.pool_id=? AND i.kind='ci_runner'
       AND NOT (
         p.local_absence_proven_at IS NOT NULL
         AND p.delayed_starts_excluded_at IS NOT NULL
         AND NOT EXISTS (
           SELECT 1 FROM capacity_allocations a
            WHERE a.placement_id=p.id AND a.state != 'released'
         )
       )";

#[tokio::test]
async fn the_capacity_count_counts_what_it_counted_before() -> Result<()> {
    let database = Database::ready().await?;
    let mut conn = database.pool.acquire().await?;
    // Bare rows, without the hosts, targets and profiles they reference.
    sqlx::query("PRAGMA foreign_keys=OFF")
        .execute(&mut *conn)
        .await?;
    // (pool, kind, absence proven, delayed starts excluded, allocation states)
    let placements: [(&str, &str, bool, bool, &[&str]); 9] = [
        ("p", "ci_runner", false, false, &["committed"]), // live: counts
        ("p", "ci_runner", false, false, &[]),            // live, no allocation yet: counts
        ("p", "ci_runner", true, false, &["committed"]),  // half proven: counts
        ("p", "ci_runner", false, true, &[]),             // half proven: counts
        ("p", "ci_runner", true, true, &["releasing", "released"]), // still held: counts once
        ("p", "ci_runner", true, true, &["released", "released"]), // settled: not counted
        ("p", "ci_runner", true, true, &[]),              // settled: not counted
        ("q", "ci_runner", false, false, &["committed"]), // another pool
        ("p", "fix_sandbox", false, false, &["committed"]), // not a CI runner
    ];
    for (n, (pool, kind, proven, excluded, allocations)) in placements.iter().enumerate() {
        let intent = format!("intent-{n}");
        let placement = format!("placement-{n}");
        sqlx::query(
            "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,
               target_id,expected_profile_revision,agent_run_id,created_at,updated_at)
             VALUES (?,?,1,?,?,'profile','target',1,?,1,1)",
        )
        .bind(&intent)
        .bind(format!("workload-{n}"))
        .bind(kind)
        .bind(pool)
        .bind((*kind == "fix_sandbox").then_some("run"))
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,
               backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,
               memory_mib,disk_bytes,state,local_absence_proven_at,delayed_starts_excluded_at,
               agent_run_id,created_at,updated_at)
             VALUES (?,?,?,1,'host','backend',1,1,'target','{}',1000,512,0,'running',?,?,?,1,1)",
        )
        .bind(&placement)
        .bind(&intent)
        .bind(format!("workload-{n}"))
        .bind(proven.then_some(2_i64))
        .bind(excluded.then_some(2_i64))
        .bind((*kind == "fix_sandbox").then_some("run"))
        .execute(&mut *conn)
        .await?;
        for (m, state) in allocations.iter().enumerate() {
            sqlx::query(
                "INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,
                   domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,released_at,
                   created_at,updated_at)
                 VALUES (?,?,'host','backend',1,?,1,1000,512,0,?,?,1,1)",
            )
            .bind(format!("allocation-{n}-{m}"))
            .bind(&placement)
            .bind(format!("domain-{m}"))
            .bind(state)
            .bind((*state == "released").then_some(3_i64))
            .execute(&mut *conn)
            .await?;
        }
    }
    for (pool, expected) in [("p", 5_i64), ("q", 1), ("none", 0)] {
        let now: i64 = sqlx::query_scalar(super::MANAGED_RUNNER_COUNT)
            .bind(pool)
            .fetch_one(&mut *conn)
            .await?;
        let before: i64 = sqlx::query_scalar(MANAGED_RUNNER_COUNT_BEFORE_0059)
            .bind(pool)
            .fetch_one(&mut *conn)
            .await?;
        assert_eq!(before, expected, "the old count of pool {pool}");
        assert_eq!(
            now, before,
            "the count of pool {pool} is what it was before 0059"
        );
    }
    drop(conn);
    database.close().await?;
    Ok(())
}

/// Records the runner a start request is for.
async fn runner(pool: &SqlitePool, id: &str, status: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO runners (id,pool_id,name,status,deleted_at,created_at,updated_at)
         VALUES (?1,'legacy-pool',?1,?2,CASE WHEN ?2='deleted' THEN 1 END,1,1)",
    )
    .bind(id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

/// #295: on 2026-12-09 a pool had 656 queued start requests whose runners were
/// deleted. A slice takes the oldest 100, so those filled every slice and the
/// pool's new requests were never looked at. With more dead requests than one
/// slice takes, older than the live one, the live one is placed in the next
/// slice and the dead ones are left alone.
#[tokio::test]
async fn requests_of_runners_that_are_gone_do_not_starve_the_pool() -> Result<()> {
    const DEAD: usize = 120;
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE runner_pools SET max_count=500 WHERE id='legacy-pool'")
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    for n in 0..DEAD {
        let id = format!("52000000-0000-4000-8000-{:012}", 295_000 + n);
        runner(
            &database.pool,
            &id,
            if n % 2 == 0 { "deleted" } else { "failed" },
        )
        .await?;
        service
            .submit_intent(&principal(), request(&format!("dead-{n}"), &id)?)
            .await?;
    }
    sqlx::query(
        "UPDATE workload_intents SET created_at=2,updated_at=2 WHERE workload_id LIKE '52000000-%'",
    )
    .execute(&database.pool)
    .await?;
    let live_runner = "52000000-0000-4000-8000-000000295999";
    runner(&database.pool, live_runner, "starting").await?;
    let live = service
        .submit_intent(&principal(), request("live", live_runner)?)
        .await?;

    let report = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(100)?)
        .await?;

    assert_eq!(
        (report.scanned, report.admitted, report.queued),
        (1, 1, 0),
        "the slice looks at the live request only: {report:?}"
    );
    let placed: Vec<String> =
        sqlx::query_scalar("SELECT intent_id FROM workload_placements WHERE id<>?")
            .bind(FIXTURE_PLACEMENT)
            .fetch_all(&database.pool)
            .await?;
    assert_eq!(placed, [live.operation_id.to_string()]);
    let untouched: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workload_intents
          WHERE status='queued' AND reason_code IS NULL AND updated_at=2",
    )
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(
        usize::try_from(untouched)?,
        DEAD,
        "no dead request is written"
    );
    database.close().await
}

/// A runner can go between the scan and its request's turn: its request is not
/// admitted then either, and nothing is written (#295).
#[tokio::test]
async fn a_request_whose_runner_went_after_the_scan_is_not_admitted() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let id = "52000000-0000-4000-8000-000000295001";
    runner(&database.pool, id, "starting").await?;
    let submission = service
        .submit_intent(&principal(), request("went", id)?)
        .await?;
    for (status, expected) in [
        ("deleted", AdmissionOutcome::Noop),
        ("failed", AdmissionOutcome::Noop),
        ("starting", AdmissionOutcome::Admitted),
    ] {
        sqlx::query("UPDATE runners SET status=? WHERE id=?")
            .bind(status)
            .bind(id)
            .execute(&database.pool)
            .await?;
        let mut tx = database.pool.begin_with("BEGIN IMMEDIATE").await?;
        let outcome = admit_operation(
            &mut tx,
            &Principal::Reconciler,
            &submission.operation_id.to_string(),
        )
        .await?;
        let reason: Option<String> =
            sqlx::query_scalar("SELECT reason_code FROM workload_intents WHERE id=?")
                .bind(submission.operation_id.to_string())
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        assert_eq!((outcome, reason), (expected, None), "a {status} runner");
    }
    database.close().await
}

/// Requests of runners that are gone take no turn, and leaving them out changes
/// nothing about the order of the others (#295; #409 relies on that order):
/// pools take turns; in a pool, a prioritised repository goes first, and so does
/// one with a job queued for longer than the pool's priority window; then the
/// oldest. A request with no runner row, of whichever kind, keeps its turn.
#[tokio::test]
async fn requests_of_runners_that_are_gone_take_no_turn_and_the_others_keep_theirs() -> Result<()> {
    // (request, pool, kind, target, created, its runner's status)
    type Request = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        i64,
        Option<&'static str>,
    );
    let database = Database::ready().await?;
    let mut conn = database.pool.acquire().await?;
    // Bare rows, without the operations, profiles and pools they reference.
    sqlx::query("PRAGMA foreign_keys=OFF")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO runner_pool_priority_repositories (pool_id,repository_id,created_at) VALUES ('p',10,1)",
    )
    .execute(&mut *conn)
    .await?;
    // A job of TARGET's repository has been queued for five minutes: longer than
    // pool q's window of three, shorter than the ten of pools p and s, which
    // set none.
    sqlx::query(
        "INSERT INTO runner_pool_priorities (pool_id,wait_minutes,updated_at) VALUES ('q',3,1)",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,
           html_url,github_created_at,github_updated_at,created_at,updated_at)
         VALUES (295,10,'CI',295,'push','in_progress','sha','https://example.invalid/295',1,1,1,1)",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO workflow_jobs (id,run_id,name,status,html_url,created_at,updated_at)
         VALUES (295,295,'job','queued','https://example.invalid/295/job',?1,?1)",
    )
    .bind(now_millis() - 5 * 60_000)
    .execute(&mut *conn)
    .await?;
    let live: [Request; 9] = [
        ("p-oldest", "p", "ci_runner", "other", 10, Some("starting")),
        ("p-no-row", "p", "ci_runner", "other", 20, None),
        ("p-flagged", "p", "ci_runner", TARGET, 30, Some("starting")),
        ("q-oldest", "q", "ci_runner", "other", 15, Some("starting")),
        ("q-sandbox", "q", "fix_sandbox", "other", 25, None),
        ("q-newest", "q", "ci_runner", "other", 40, Some("online")),
        ("q-waited", "q", "ci_runner", TARGET, 50, Some("starting")),
        ("s-oldest", "s", "ci_runner", "other", 12, Some("starting")),
        (
            "s-in-window",
            "s",
            "ci_runner",
            TARGET,
            60,
            Some("starting"),
        ),
    ];
    let gone: [Request; 8] = [
        ("p-gone-1", "p", "ci_runner", "other", 1, Some("deleted")),
        ("p-gone-2", "p", "ci_runner", "other", 15, Some("failed")),
        ("p-gone-3", "p", "ci_runner", TARGET, 2, Some("deleted")),
        ("q-gone-1", "q", "ci_runner", "other", 1, Some("failed")),
        ("q-gone-2", "q", "ci_runner", "other", 20, Some("deleted")),
        ("q-gone-3", "q", "ci_runner", TARGET, 3, Some("failed")),
        ("r-gone-1", "r", "ci_runner", "other", 3, Some("deleted")),
        ("s-gone-1", "s", "ci_runner", TARGET, 2, Some("deleted")),
    ];
    let expected = [
        // Each pool's first, the oldest of them first, and so on.
        "s-oldest",
        "p-flagged",
        "q-waited",
        "p-oldest",
        "q-oldest",
        "s-in-window",
        "p-no-row",
        "q-sandbox",
        "q-newest",
    ];
    for (requests, which) in [(&live[..], "without"), (&gone[..], "with")] {
        for (id, pool, kind, target, created, status) in requests.iter().copied() {
            sqlx::query(
                "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,
                   target_id,expected_profile_revision,agent_run_id,created_at,updated_at)
                 VALUES (?1,?1,1,?2,?3,'profile',?4,1,?5,?6,?6)",
            )
            .bind(id)
            .bind(kind)
            .bind(pool)
            .bind(target)
            .bind((kind == "fix_sandbox").then_some("run"))
            .bind(created)
            .execute(&mut *conn)
            .await?;
            if let Some(status) = status {
                sqlx::query(
                    "INSERT INTO runners (id,pool_id,name,status,created_at,updated_at)
                     VALUES (?1,?2,?1,?3,1,1)",
                )
                .bind(id)
                .bind(pool)
                .bind(status)
                .execute(&mut *conn)
                .await?;
            }
        }
        let order: Vec<String> = sqlx::query(super::QUEUED_SCAN)
            .bind(now_millis())
            .bind(100_i64)
            .fetch_all(&mut *conn)
            .await?
            .iter()
            .map(|row| row.get("id"))
            .collect();
        assert_eq!(order, expected, "{which} requests of runners that are gone");
    }
    drop(conn);
    database.close().await
}

/// The requests of a pool that is first on shared machines (#461) come before all
/// others, save one of each platform of another pool that got no place in the last
/// hour, so that none starves. How long that request waits says nothing: requests are
/// given up after ten minutes and made anew. Which requests a slice looks at does not
/// change, so a first pool that no machine can serve hides nobody. With no first pool
/// in line nothing changes.
#[tokio::test]
async fn requests_of_a_pool_that_is_first_come_before_the_others() -> Result<()> {
    const MINUTE: i64 = 60_000;
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let mut conn = database.pool.acquire().await?;
    sqlx::query("PRAGMA foreign_keys=OFF")
        .execute(&mut *conn)
        .await?;
    let template: String = sqlx::query_scalar("SELECT id FROM pool_execution_profiles LIMIT 1")
        .fetch_one(&mut *conn)
        .await?;
    let now = now_millis();
    // (request, pool, minutes it has waited)
    for (id, pool, waited) in [
        ("a-1", "a", 9),
        ("a-2", "a", 8),
        ("a-3", "a", 5),
        ("a-arm", "a", 1),
        ("b-1", "b", 7),
        ("b-2", "b", 6),
        ("m-1", "m", 3),
        ("m-2", "m", 2),
        ("m-3", "m", 1),
        // Placed already: pool a's last place on its first platform, and pool b's.
        ("a-placed", "a", 61),
        ("b-placed", "b", 59),
    ] {
        sqlx::query(
            "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,
               target_id,expected_profile_revision,status,created_at,updated_at)
             VALUES (?1,?1,1,'ci_runner',?2,
               CASE WHEN ?2='m' THEN ?3 WHEN ?1='a-arm' THEN 'a-arm' ELSE ?2 END,'other',1,
               CASE WHEN ?1 LIKE '%-placed' THEN 'admitted' ELSE 'queued' END,?4,?4)",
        )
        .bind(id)
        .bind(pool)
        .bind(&template)
        .bind(now - waited * MINUTE)
        .execute(&mut *conn)
        .await?;
    }
    for (config, limit, expected) in [
        (
            "{}",
            100_i64,
            &[
                "a-1", "b-1", "m-1", "a-2", "b-2", "m-2", "a-3", "m-3", "a-arm",
            ][..],
        ),
        (
            r#"{"first_on_shared_machines":true}"#,
            100,
            &[
                "a-1", "a-arm", "m-1", "m-2", "m-3", "b-1", "a-2", "b-2", "a-3",
            ],
        ),
        (
            r#"{"first_on_shared_machines":true}"#,
            4,
            &["a-1", "m-1", "b-1", "a-2"],
        ),
    ] {
        sqlx::query("UPDATE pool_execution_profiles SET config_json=? WHERE id=?")
            .bind(config)
            .bind(&template)
            .execute(&mut *conn)
            .await?;
        let order: Vec<String> = sqlx::query(super::QUEUED_SCAN)
            .bind(now)
            .bind(limit)
            .fetch_all(&mut *conn)
            .await?
            .iter()
            .map(|row| row.get("id"))
            .collect();
        assert_eq!(order, expected, "{config}, at most {limit}");
    }
    drop(conn);
    database.close().await
}

/// What tells a request's runner is gone is one look-up by the runner's key,
/// and neither statement of admission, nor the sweep of such requests, walks a
/// table that keeps history (#295): the scan and the sweep read the requests that
/// are queued, the other statement the one it is about. Production keeps no
/// planner statistics, and neither does this database.
#[tokio::test]
async fn whether_a_requests_runner_is_gone_is_looked_up_by_its_key() -> Result<()> {
    let database = Database::ready().await?;
    for (sql, requests, runner) in [
        (
            super::QUEUED_SCAN,
            "SEARCH i USING INDEX workload_intents_queue_idx (status=?)",
            "SEARCH gone USING INDEX sqlite_autoindex_runners_1 (id=?)",
        ),
        (
            super::INTENT_TO_ADMIT,
            "SEARCH i USING INDEX sqlite_autoindex_workload_intents_1 (id=?)",
            "SEARCH gone USING INDEX sqlite_autoindex_runners_1 (id=?)",
        ),
        (
            crate::fleet::service::REQUESTS_OF_GONE_RUNNERS,
            "SEARCH i USING INDEX workload_intents_queue_idx (status=?)",
            // The same look-up, as a join that stops at the first row.
            "SEARCH gone EXISTS USING INDEX sqlite_autoindex_runners_1 (id=?)",
        ),
    ] {
        let plan: Vec<String> =
            sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
                .fetch_all(&database.pool)
                .await?
                .iter()
                .map(|row| row.get::<String, _>("detail"))
                .collect();
        assert!(
            plan.iter().any(|step| step == runner),
            "the runner is looked up by its key: {plan:?}"
        );
        let reads: Vec<&String> = plan
            .iter()
            .filter(|step| step.starts_with("SEARCH i ") || step.starts_with("SCAN i"))
            .collect();
        assert_eq!(reads, [requests], "how the requests are read: {plan:?}");
        for step in &plan {
            assert!(
                !step.contains("AUTOMATIC")
                    // The scan sorts the queued requests it found, in subqueries; the
                    // one with the slice's requests is `waits`.
                    && (!step.starts_with("SCAN")
                        || step.starts_with("SCAN (subquery")
                        || step == "SCAN waits"),
                "no table is read in full: {plan:?}"
            );
        }
    }
    database.close().await
}

/// A deletion looks its runner's request up under the write lock, so it goes by
/// the runner and doesn't read every request that waits (#295).
#[tokio::test]
async fn a_deletion_looks_its_request_up_by_the_runner() -> Result<()> {
    let database = Database::ready().await?;
    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        crate::fleet::service::REQUEST_OF_RUNNER
    )))
    .fetch_all(&database.pool)
    .await?
    .iter()
    .map(|row| row.get("detail"))
    .collect();
    assert!(
        matches!(plan.as_slice(), [step] if step.starts_with("SEARCH workload_intents USING INDEX ")
            && step.ends_with(" (workload_id=?)")),
        "{plan:?}"
    );
    database.close().await
}

/// The sweep cancels every waiting request of a runner that is deleted or
/// failed, also more than one transaction takes, with their operations, and no
/// other: not one of a runner that starts or runs, nor of a workload without a
/// runner's row, nor one a machine has taken already. It writes no runner. A
/// deletion cancels the request of its own runner only, by the same rules (#295).
#[tokio::test]
async fn requests_of_runners_that_are_gone_are_cancelled_and_no_others() -> Result<()> {
    const GONE: usize = 230;
    async fn state(pool: &SqlitePool, runner: &str) -> Result<(String, String)> {
        Ok(sqlx::query_as(
            "SELECT i.status,o.status FROM workload_intents i JOIN fleet_operations o ON o.id=i.id
              WHERE i.workload_id=?",
        )
        .bind(runner)
        .fetch_one(pool)
        .await?)
    }
    let is = |request: &str| (request.to_owned(), request.to_owned());
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let service = FleetService::new(database.pool.clone());
    let id = |n: usize| format!("52000000-0000-4000-8000-{:012}", 296_000 + n);
    let submit = async |n: usize| {
        service
            .submit_intent(&principal(), request(&format!("sweep-{n}"), &id(n))?)
            .await?;
        anyhow::Ok(id(n))
    };
    let placed = submit(900).await?;
    runner(&database.pool, &placed, "starting").await?;
    service.admit_queued(&Principal::Reconciler, 100).await?;
    // As when a machine took it between the sweep's read and its write.
    sqlx::query("UPDATE workload_intents SET status='queued' WHERE workload_id=?")
        .bind(&placed)
        .execute(&database.pool)
        .await?;
    sqlx::query("UPDATE runners SET status='deleted' WHERE id=?")
        .bind(&placed)
        .execute(&database.pool)
        .await?;
    let before = state(&database.pool, &placed).await?;
    for (n, status) in [(901, "starting"), (902, "online"), (903, "starting")] {
        runner(&database.pool, &submit(n).await?, status).await?;
    }
    let without_a_row = submit(904).await?;
    for n in 0..GONE {
        let status = if n % 2 == 0 { "deleted" } else { "failed" };
        runner(&database.pool, &submit(n).await?, status).await?;
    }

    let mut tx = database.pool.begin_with("BEGIN IMMEDIATE").await?;
    for of in [&id(903), &placed] {
        crate::fleet::service::cancel_request_of_runner_in(&mut tx, of).await?;
    }
    tx.commit().await?;
    let kept = async || {
        for alive in [&id(901), &id(902), &without_a_row] {
            assert_eq!(state(&database.pool, alive).await?, is("queued"), "{alive}");
        }
        assert_eq!(state(&database.pool, &placed).await?, before, "placed");
        anyhow::Ok(())
    };
    kept().await?;
    assert_eq!(state(&database.pool, &id(903)).await?, is("cancelled"));
    assert_eq!(state(&database.pool, &id(0)).await?, is("queued"));

    assert_eq!(service.cancel_requests_of_gone_runners().await?, GONE);
    for n in 0..GONE {
        assert_eq!(state(&database.pool, &id(n)).await?, is("cancelled"), "{n}");
    }
    kept().await?;
    let written: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runners WHERE updated_at<>1")
        .fetch_one(&database.pool)
        .await?;
    assert_eq!(written, 0, "the sweep wrote a runner's row");
    assert_eq!(service.cancel_requests_of_gone_runners().await?, 0);
    database.close().await
}

#[path = "admission_turns_tests.rs"]
mod turns_tests;

#[path = "admission_lock_tests.rs"]
mod lock_tests;
#[path = "admission_room_tests.rs"]
mod room_tests;
#[path = "admission_shared_tests.rs"]
mod shared_tests;

/// Nearly every runner row is a deleted one, and the pool's count runs inside
/// admission's write transaction.
#[tokio::test]
async fn the_unplaced_runner_count_reads_only_live_runners() -> Result<()> {
    let pool = SqlitePool::connect("sqlite::memory:").await?;
    MIGRATOR.run(&pool).await?;
    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        super::UNPLACED_RUNNER_COUNT
    )))
    .fetch_all(&pool)
    .await?
    .iter()
    .map(|row| row.get("detail"))
    .collect();
    assert!(
        plan.iter()
            .any(|step| step.contains("INDEX runners_live_pool_idx (pool_id=?)")),
        "{plan:?}"
    );
    Ok(())
}
