//! The protocol supervisor: enrolls once, then keeps one authenticated session
//! open with a handshake, a complete inventory and regular heartbeats.
//!
//! A heartbeat or an inventory refresh the server can't answer (a 5xx, a 429
//! or a transport error) is resent unchanged, with capped, jittered backoff,
//! until the observation lease the server last granted runs out: a database
//! too busy to answer for a few seconds must not turn every agent's next
//! request into a new session (#179). Any other failure, and one that
//! outlasts the lease, drops the session and reconnects with the same
//! backoff; a long outage never strands the host. A rejected credential or an
//! incompatible server stops the loop, because retrying can't fix either.

use std::{future::Future, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gridops_core::fleet::{
    ids::{
        AuthoritySessionId, ControlPlaneIncarnation, Generation, HostEpoch, HostId, OperationId,
        UpstreamText,
    },
    protocol::{
        agent::ExpectedAgentSession,
        inventory::{
            HandshakeRequest, HeartbeatRequest, InventoryReport, InventoryRequest, ObservedBackend,
            ObservedSample, PROTOCOL_CURRENT, PROTOCOL_V1, PendingRotation, ProtocolNegotiation,
            ProtocolRange,
        },
        primitives::{BrowserCounter, WireTimestamp},
    },
};
use rand::RngExt as _;
use secrecy::SecretString;
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    activity,
    client::{Client, ClientError},
    dispatch::{Dispatcher, Registration, Trust},
    helper::{Bootstrap, NoRuntime, RuntimeHelper},
    journal::{Identity, Journal},
    logs::LogBuffer,
    output, probe,
};

/// The agent version reported in the handshake: the release version with the build number (`0.1.3+build.412`), so an
/// upgraded agent is told apart from the one it replaced even when the release version is the same.
pub const AGENT_VERSION: &str = gridops_core::build_info::FULL_VERSION;
const MAX_HEARTBEAT: Duration = Duration::from_secs(15);
const INVENTORY_REFRESH: Duration = Duration::from_secs(30);
/// How far back a reconnecting agent looks for results the server never got.
const RESULT_REDELIVERY_WINDOW: Duration = Duration::from_hours(24);
const LOG_UPLOAD_INTERVAL: Duration = Duration::from_secs(5);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The wait before a start's registration material is fetched again after
/// `GridOps` couldn't hand it over. It doubles after each fetch, up to
/// [`MATERIAL_MAX_BACKOFF`] (#339).
const MATERIAL_FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MATERIAL_MAX_BACKOFF: Duration = Duration::from_secs(4);
/// No fetch of the material begins with less than this left before the
/// start's deadline, so the start itself still has room to run.
const ROOM_FOR_THE_START: Duration = Duration::from_secs(8);

/// Why the supervisor stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Shutdown,
    /// The server doesn't speak this agent's protocol. The host stays in
    /// maintenance until the agent is upgraded.
    Incompatible,
    /// The credential was revoked or replaced; the host needs recovery.
    CredentialRejected,
}

pub struct Supervisor<H = NoRuntime> {
    client: Client,
    journal: Journal,
    name: String,
    heartbeat: Duration,
    dispatcher: Arc<Dispatcher<Arc<H>>>,
    /// Held while a command runs, so a new session waits for it to finish
    /// before reporting what the journal holds.
    in_flight: Arc<tokio::sync::Mutex<()>>,
    probe: Arc<H>,
    measure: fn() -> probe::Measurement,
    /// The disk rates' baseline (#363). Only building a sample reads it.
    disks: std::sync::Mutex<probe::DiskIoReader>,
    logs: Option<LogBuffer>,
}

/// What the heartbeat loop learns and the command loop needs.
#[derive(Clone)]
pub(crate) struct Authority {
    pub(crate) credential: Arc<SecretString>,
    generation: Generation,
    pub(crate) expires_at: Option<WireTimestamp>,
}

impl Supervisor<NoRuntime> {
    pub fn new(client: Client, journal: Journal, name: String) -> Self {
        let runtime = Arc::new(NoRuntime);
        Self {
            dispatcher: Arc::new(Dispatcher::new(
                journal.clone(),
                Arc::clone(&runtime),
                Trust::default(),
            )),
            in_flight: Arc::default(),
            client,
            journal,
            name,
            heartbeat: MAX_HEARTBEAT,
            probe: runtime,
            measure: probe::measure,
            disks: std::sync::Mutex::new(probe::DiskIoReader::for_host()),
            logs: None,
        }
    }
}

impl<H: RuntimeHelper + 'static> Supervisor<H> {
    /// Runs commands through `runtime`, with the operator's declared trust.
    pub fn with_runtime<R: RuntimeHelper>(self, runtime: R, trust: Trust) -> Supervisor<R> {
        let runtime = Arc::new(runtime);
        Supervisor {
            dispatcher: Arc::new(Dispatcher::new(
                self.journal.clone(),
                Arc::clone(&runtime),
                trust,
            )),
            in_flight: self.in_flight,
            client: self.client,
            journal: self.journal,
            name: self.name,
            heartbeat: self.heartbeat,
            probe: runtime,
            measure: self.measure,
            disks: self.disks,
            logs: self.logs,
        }
    }

    /// Uploads the agent's log lines collected in `logs` while connected.
    #[must_use]
    pub fn with_logs(mut self, logs: LogBuffer) -> Self {
        self.logs = Some(logs);
        self
    }

    /// Replaces how the host's memory and load are read (tests, or hosts
    /// with their own metrics source).
    #[must_use]
    pub const fn with_measurements(mut self, measure: fn() -> probe::Measurement) -> Self {
        self.measure = measure;
        self
    }

    /// Replaces how the rates of the disks behind Docker and the runner
    /// workspaces are read (tests, or a host whose Docker data root is not
    /// the default).
    #[must_use]
    pub fn with_disk_io(mut self, reader: probe::DiskIoReader) -> Self {
        self.disks = std::sync::Mutex::new(reader);
        self
    }

    /// The root domain's sample at `observed_at`: the host's measurement and
    /// its disks' rates since the last sample.
    /// On a session of protocol `version`, without the fields that version
    /// lacks (#381). The disks are read either way, so their rates stay
    /// relative to the previous sample.
    fn root_sample(
        &self,
        observed_at: WireTimestamp,
        version: u16,
    ) -> Result<ObservedSample, ClientError> {
        let mut sample = probe::root_sample(observed_at, (self.measure)()).map_err(internal)?;
        sample.io_disks = self
            .disks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sample();
        Ok(sample.for_protocol(version))
    }

    /// The runtime's backends, on a session of protocol `version` without the
    /// capabilities that version lacks (#394).
    async fn backends(&self, version: u16) -> Vec<ObservedBackend> {
        self.probe
            .backends()
            .await
            .into_iter()
            .map(|backend| backend.for_protocol(version))
            .collect()
    }

    /// Heartbeats more often than the server's lease requires (tests, or a
    /// host that wants faster command pickup). Never slower than the lease.
    #[must_use]
    pub const fn with_heartbeat(mut self, interval: Duration) -> Self {
        self.heartbeat = interval;
        self
    }

    /// Consumes a one-time enrollment code and stores the credential. The
    /// host stays pending until an administrator approves it.
    pub async fn enroll(&self, code: &str, hardware_fingerprint: Option<&str>) -> Result<()> {
        anyhow::ensure!(
            self.journal.identity().await?.is_none(),
            "this agent is already enrolled"
        );
        self.enroll_replacing(code, hardware_fingerprint).await
    }

    /// Enrolls even when an identity exists: used with a recovery code after
    /// an administrator recovered the machine. The new credential replaces
    /// the old one; the server decides whether it's the same host.
    pub async fn enroll_replacing(
        &self,
        code: &str,
        hardware_fingerprint: Option<&str>,
    ) -> Result<()> {
        let enrollment = self
            .client
            .enroll(code, &self.name, hardware_fingerprint)
            .await?;
        self.journal
            .store_identity(&Identity {
                host_id: enrollment.host_id,
                host_epoch: gridops_core::fleet::ids::HostEpoch::new(1)?,
                credential: SecretString::from(enrollment.credential),
                credential_generation: enrollment.credential_generation,
            })
            .await
    }

    pub async fn run(&self, shutdown: impl Future<Output = ()>) -> Result<Stop> {
        self.journal
            .identity()
            .await?
            .context("this agent isn't enrolled yet")?;
        tokio::pin!(shutdown);
        let mut failures = 0_u32;
        loop {
            let error = tokio::select! {
                () = &mut shutdown => return Ok(Stop::Shutdown),
                result = self.session(&mut failures) => match result {
                    Ok(stop) => return Ok(stop),
                    Err(error) => error,
                },
            };
            if matches!(error, ClientError::Unauthenticated) {
                return Ok(Stop::CredentialRejected);
            }
            let delay = backoff(failures);
            failures = failures.saturating_add(1);
            tracing::warn!(%error, ?delay, "fleet session ended; reconnecting");
            tokio::select! {
                () = &mut shutdown => return Ok(Stop::Shutdown),
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// One session. Returns only on failure or a terminal stop.
    async fn session(&self, failures: &mut u32) -> Result<Stop, ClientError> {
        let identity = self
            .journal
            .identity()
            .await
            .map_err(internal)?
            .ok_or_else(|| internal("identity is missing"))?;
        let credential = identity.credential;
        self.deliver_results(identity.host_id, &credential).await?;
        let session_id = new_id::<AuthoritySessionId>()?;
        let boot_id = text(&probe::boot_id())?;
        let handshake = self
            .client
            .handshake(
                identity.host_id,
                &credential,
                &HandshakeRequest::new(
                    new_id::<OperationId>()?,
                    session_id,
                    boot_id.clone(),
                    ProtocolRange::new(PROTOCOL_V1, PROTOCOL_CURRENT).map_err(internal)?,
                    text(AGENT_VERSION)?,
                    // The credential is bound to the host's epoch; the server
                    // reports it, which also covers recovery.
                    None,
                )
                .with_results_flushed()
                // The dispatcher answers `CleanupPlacement` (#331).
                .with_cleans_by_placement(),
            )
            .await?;
        // The version the server settled on decides what a sample and a backend
        // may carry (#381, #394). An answer outside the range this agent offered is as
        // incompatible as none.
        let protocol = match handshake.negotiated_protocol {
            ProtocolNegotiation::Supported { version } => u16::try_from(version.get())
                .ok()
                .filter(|version| (PROTOCOL_V1..=PROTOCOL_CURRENT).contains(version)),
            ProtocolNegotiation::Incompatible => None,
        };
        let Some(protocol) = protocol else {
            return Ok(Stop::Incompatible);
        };
        let observed_at = now()?;
        let backends = self.backends(protocol).await;
        let offered = backends
            .iter()
            .map(|backend| {
                format!(
                    "{} {}/{} {}",
                    activity::snake(&backend.runtime_kind),
                    activity::snake(&backend.execution_os),
                    activity::snake(&backend.architecture),
                    activity::snake(&backend.readiness)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let report = InventoryReport::new(
            handshake.host_epoch,
            handshake.control_plane_incarnation,
            session_id,
            boot_id.clone(),
            BrowserCounter::new(1).map_err(internal)?,
            observed_at,
            vec![probe::root_domain(&self.name, (self.measure)()).map_err(internal)?],
            backends,
            Vec::new(),
            vec![self.root_sample(observed_at, protocol)?],
        )
        .map_err(internal)?;
        let inventory = self
            .client
            .inventory(
                identity.host_id,
                &credential,
                &InventoryRequest::new(new_id::<OperationId>()?, report).map_err(internal)?,
            )
            .await?;
        *failures = 0;
        let interval =
            Duration::from_millis(inventory.lease.heartbeat_ms.get()).min(self.heartbeat);
        // The observation lease the server last granted. A heartbeat or an
        // inventory refresh it can't answer is resent until then.
        let mut lease_expires_at = inventory.lease.expires_at;
        tracing::info!(
            session = %activity::short(&session_id.to_string()),
            heartbeat = ?interval,
            protocol,
            backends = %offered,
            "connected to GridOps as {}",
            self.name
        );
        let (authority, watcher) = watch::channel(Authority {
            credential: Arc::new(credential),
            generation: identity.credential_generation,
            expires_at: None,
        });
        let context = SessionContext {
            host_id: identity.host_id,
            host_epoch: handshake.host_epoch,
            control_plane_incarnation: handshake.control_plane_incarnation,
            authority_session_id: session_id,
        };
        let heartbeats = async {
            let mut sequence = 1_u64;
            let mut inventory_sequence = 1_u64;
            let mut inventory_at = tokio::time::Instant::now();
            let mut authorized = None;
            loop {
                tokio::time::sleep(interval).await;
                sequence += 1;
                let current = authority.borrow().clone();
                if inventory_at.elapsed() >= INVENTORY_REFRESH {
                    // Backend probes count as fresh for 45 seconds.
                    inventory_sequence += 1;
                    let observed_at = now()?;
                    let report = InventoryReport::new(
                        handshake.host_epoch,
                        handshake.control_plane_incarnation,
                        session_id,
                        boot_id.clone(),
                        BrowserCounter::new(inventory_sequence).map_err(internal)?,
                        observed_at,
                        vec![probe::root_domain(&self.name, (self.measure)()).map_err(internal)?],
                        self.backends(protocol).await,
                        Vec::new(),
                        vec![self.root_sample(observed_at, protocol)?],
                    )
                    .map_err(internal)?;
                    let request = InventoryRequest::new(new_id::<OperationId>()?, report)
                        .map_err(internal)?;
                    let refreshed = resend_while_leased("inventory", lease_expires_at, || {
                        self.client
                            .inventory(identity.host_id, &current.credential, &request)
                    })
                    .await?;
                    lease_expires_at = refreshed.lease.expires_at;
                    inventory_at = tokio::time::Instant::now();
                }
                let observed_at = now()?;
                let request = HeartbeatRequest::new(
                    new_id::<OperationId>()?,
                    handshake.host_epoch,
                    handshake.control_plane_incarnation,
                    session_id,
                    boot_id.clone(),
                    BrowserCounter::new(sequence).map_err(internal)?,
                    observed_at,
                    vec![self.root_sample(observed_at, protocol)?],
                )
                .map_err(internal)?;
                let heartbeat = resend_while_leased("heartbeat", lease_expires_at, || {
                    self.client
                        .heartbeat(identity.host_id, &current.credential, &request)
                })
                .await?;
                lease_expires_at = heartbeat.lease.expires_at;
                let granted = heartbeat.work_authority_expires_at.is_some();
                if authorized != Some(granted) {
                    if granted {
                        tracing::info!("GridOps granted work authority; taking commands");
                    } else {
                        tracing::warn!(
                            "GridOps is withholding work authority, so this machine takes no commands; check that it's approved and active under Machines"
                        );
                    }
                    authorized = Some(granted);
                }
                let mut next = current.clone();
                next.expires_at = heartbeat.work_authority_expires_at;
                if let Some(rotation) = heartbeat.pending_rotation {
                    // The session continues; only the credential changes.
                    next.credential = Arc::new(
                        self.rotate(identity.host_id, &current.credential, rotation)
                            .await?,
                    );
                    next.generation = rotation.next_generation;
                }
                authority.send_replace(next);
            }
        };
        let uploads = self.ship_logs(context.host_id, authority.subscribe());
        let output = output::ship(output::Shipper {
            client: self.client.clone(),
            journal: self.journal.clone(),
            runtime: Arc::clone(&self.probe),
            host_id: context.host_id,
            authority_session: context.authority_session_id,
            authority: authority.subscribe(),
        });
        tokio::select! {
            result = heartbeats => result,
            result = self.commands(&context, watcher) => result,
            () = uploads => Ok(Stop::Shutdown),
            () = output => Ok(Stop::Shutdown),
        }
    }

    /// Uploads collected log lines every few seconds. Failures put the batch
    /// back and never end the session; heartbeats decide that.
    async fn ship_logs(&self, host_id: HostId, authority: watch::Receiver<Authority>) {
        let Some(logs) = &self.logs else {
            return std::future::pending().await;
        };
        loop {
            tokio::time::sleep(LOG_UPLOAD_INTERVAL).await;
            loop {
                let (lines, dropped) = logs.take();
                if lines.is_empty() && dropped == 0 {
                    break;
                }
                let credential = authority.borrow().credential.clone();
                if self
                    .client
                    .post_logs(host_id, &credential, &lines, dropped)
                    .await
                    .is_err()
                {
                    logs.restore(lines, dropped);
                    break;
                }
            }
        }
    }

    /// Long-polls for commands while the session holds work authority and
    /// runs each through the journal-backed dispatcher.
    async fn commands(
        &self,
        context: &SessionContext,
        mut authority: watch::Receiver<Authority>,
    ) -> Result<Stop, ClientError> {
        loop {
            let current = authority.borrow_and_update().clone();
            if current
                .expires_at
                .is_none_or(|expires| expires <= now().unwrap_or(expires))
            {
                // No authority yet: wait for the next heartbeat.
                if authority.changed().await.is_err() {
                    return Err(internal("session ended"));
                }
                continue;
            }
            let commands = self
                .client
                .poll_commands(
                    context.host_id,
                    &current.credential,
                    context.authority_session_id,
                )
                .await?;
            // The poll can wait 25 s while heartbeats renew authority, so the
            // commands are checked against the authority held now, not the one
            // read before polling. A start deadline may run past the older one.
            let fresh = authority.borrow().clone();
            let Some(expires_at) = fresh.expires_at else {
                // Authority was withdrawn while polling; these commands fail
                // validation, so leave them to expire.
                continue;
            };
            let session = ExpectedAgentSession {
                host_id: context.host_id,
                host_epoch: context.host_epoch,
                control_plane_incarnation: context.control_plane_incarnation,
                authority_session_id: context.authority_session_id,
                credential_generation: fresh.generation,
                authority_expires_at: expires_at,
            };
            for command in commands {
                let body = serde_json::to_vec(&command).map_err(internal)?;
                let registration = match command["operation"]["bootstrap_reference"].as_str() {
                    Some(reference) => {
                        let deadline =
                            serde_json::from_value::<WireTimestamp>(command["deadline_at"].clone())
                                .ok();
                        self.registration(context.host_id, &authority, reference, deadline)
                            .await
                    }
                    None => Registration::Absent,
                };
                // The command runs to the end even if this session drops
                // meanwhile, so its result reaches the journal and the next
                // session delivers it.
                let in_flight = Arc::clone(&self.in_flight).lock_owned().await;
                let dispatcher = Arc::clone(&self.dispatcher);
                let (session, now) = (session.clone(), now()?);
                let dispatched = tokio::spawn(async move {
                    let _in_flight = in_flight;
                    dispatcher
                        .dispatch_with(&body, &session, now, registration)
                        .await
                })
                .await
                .map_err(internal)?;
                match dispatched {
                    Ok(result) => {
                        let latest = authority.borrow().credential.clone();
                        self.client
                            .post_result(context.host_id, &latest, &result)
                            .await?;
                        self.journal
                            .delivered(result.command_id)
                            .await
                            .map_err(internal)?;
                    }
                    Err(error) => tracing::warn!(%error, "refused a fleet command"),
                }
            }
        }
    }
}

impl<H: RuntimeHelper> Supervisor<H> {
    /// The registration material a start references. A fetch `GridOps`'s own
    /// API can't answer (a 5xx or 429, a timeout or a connection error) is
    /// made again after 1 s, then 2 s, then every 4 s, while the next fetch
    /// would still begin at least [`ROOM_FOR_THE_START`] before the start's
    /// `deadline`; after that the start fails as the control plane's failure
    /// (#339). A 4xx is final at once and the start goes without material, as
    /// does one whose material is never fetched. Each fetch uses the
    /// credential the session holds then, in case it was rotated meanwhile.
    async fn registration(
        &self,
        host_id: HostId,
        authority: &watch::Receiver<Authority>,
        reference: &str,
        deadline: Option<WireTimestamp>,
    ) -> Registration {
        let mut delay = MATERIAL_FIRST_BACKOFF;
        let mut fetches = 1_u32;
        loop {
            let credential = Arc::clone(&authority.borrow().credential);
            // A fetch the API sits on is cut [`ROOM_FOR_THE_START`] before the
            // deadline, so a hung fetch still ends as the control plane's
            // failure in time instead of taking the whole deadline with it (the
            // client's own timeout, 30 s, is as long as a start's deadline). A
            // deadline with less room than that is left to the client's timeout.
            let cut = deadline
                .map(|deadline| {
                    deadline
                        .millis()
                        .saturating_sub(gridops_core::now_millis())
                        .saturating_sub(millis(ROOM_FOR_THE_START))
                })
                .filter(|left| *left > 0);
            let fetch = self.client.bootstrap(host_id, &credential, reference);
            let fetched = match cut {
                Some(left) => {
                    tokio::time::timeout(Duration::from_millis(left.unsigned_abs()), fetch)
                        .await
                        .unwrap_or_else(|_| {
                            Err(ClientError::Unavailable(
                                "no answer before too little of the start's deadline was left"
                                    .to_owned(),
                            ))
                        })
                }
                None => fetch.await,
            };
            let error = match fetched {
                Ok(material) => return Registration::Fetched(Bootstrap(material)),
                Err(ClientError::Unavailable(error)) => error,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "GridOps refused the start's registration material; the start can't run"
                    );
                    return Registration::Absent;
                }
            };
            // What would be left of the deadline when the next fetch began.
            let room = deadline.map_or(i64::MIN, |deadline| {
                deadline
                    .millis()
                    .saturating_sub(gridops_core::now_millis())
                    .saturating_sub(millis(delay))
            });
            if room < millis(ROOM_FOR_THE_START) {
                tracing::warn!(
                    %error,
                    fetches,
                    "GridOps couldn't hand over the start's registration material in time; \
                     failing the start as GridOps's own failure, which it retries"
                );
                return Registration::Unavailable;
            }
            tracing::info!(
                %error,
                ?delay,
                fetches,
                "GridOps couldn't hand over the start's registration material; fetching it again"
            );
            tokio::time::sleep(delay).await;
            delay = delay.saturating_mul(2).min(MATERIAL_MAX_BACKOFF);
            fetches = fetches.saturating_add(1);
        }
    }
}

struct SessionContext {
    host_id: HostId,
    host_epoch: HostEpoch,
    control_plane_incarnation: ControlPlaneIncarnation,
    authority_session_id: AuthoritySessionId,
}

impl<H: RuntimeHelper> Supervisor<H> {
    /// Delivers every journaled result the server hasn't taken: a reply lost
    /// with the last session would otherwise leave its command uncertain and
    /// the host without work. Afterwards the handshake can tell the server
    /// that commands with no result never arrived here. A command that was
    /// interrupted part way is reported as what its leftovers show.
    async fn deliver_results(
        &self,
        host_id: HostId,
        credential: &SecretString,
    ) -> Result<(), ClientError> {
        let _in_flight = self.in_flight.lock().await;
        let since = gridops_core::now_millis() - RESULT_REDELIVERY_WINDOW.as_millis() as i64;
        let undelivered = self.journal.undelivered(since).await.map_err(internal)?;
        if !undelivered.is_empty() {
            tracing::info!(
                "reporting {} command results GridOps didn't get before the reconnect",
                undelivered.len()
            );
        }
        for (envelope, result) in undelivered {
            let result = match result {
                Some(result) => result,
                None => self
                    .dispatcher
                    .interrupted(&envelope, now()?)
                    .await
                    .map_err(internal)?,
            };
            match self.client.post_result(host_id, credential, &result).await {
                // A refusal is final: the command belongs to an earlier
                // epoch or no longer exists, and retrying changes nothing.
                Ok(()) => {}
                Err(ClientError::Refused(code))
                    if !matches!(
                        code,
                        gridops_core::fleet::protocol::browser::ErrorCode::RateLimited
                    ) => {}
                Err(error) => return Err(error),
            }
            self.journal
                .delivered(envelope.command_id)
                .await
                .map_err(internal)?;
        }
        Ok(())
    }

    async fn rotate(
        &self,
        host_id: HostId,
        credential: &SecretString,
        rotation: PendingRotation,
    ) -> Result<SecretString, ClientError> {
        let next = self
            .journal
            .rotation_secret(rotation.operation_id, rotation.next_generation, || {
                URL_SAFE_NO_PAD.encode(rand::rng().random::<[u8; 32]>())
            })
            .await
            .map_err(internal)?;
        self.client
            .exchange_rotation(host_id, credential, rotation.operation_id, &next)
            .await?;
        self.client
            .acknowledge_rotation(host_id, &next, rotation.operation_id)
            .await?;
        self.journal
            .finish_rotation(&next, rotation.next_generation)
            .await
            .map_err(internal)?;
        tracing::info!(
            generation = rotation.next_generation.get(),
            "host credential rotated"
        );
        Ok(next)
    }
}

/// Full-jitter exponential backoff from 1 s, capped at 30 s.
fn backoff(failures: u32) -> Duration {
    let ceiling = MIN_BACKOFF
        .saturating_mul(2_u32.saturating_pow(failures.min(5)))
        .min(MAX_BACKOFF);
    let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rand::rng().random_range(MIN_BACKOFF.as_millis() as u64..=millis))
}

/// Sends a heartbeat or an inventory refresh, and resends the identical
/// request while the server answers [`ClientError::Unavailable`] and the
/// observation lease `lease_expires_at` still runs. The server answers a
/// resent heartbeat or inventory (same operation, sequence and body) from what
/// it stored, so a first attempt that did commit is not counted twice.
///
/// The deadline is the lease held when the request was first sent and is
/// never re-read, and the last wait is cut short at it: past the lease the
/// server no longer keeps the session open, so the error is returned and the
/// session ends. Every other error is returned at once. `send` must wrap only
/// the client call, because [`internal`] errors are `Unavailable` too.
async fn resend_while_leased<T, F>(
    request: &str,
    lease_expires_at: WireTimestamp,
    mut send: impl FnMut() -> F,
) -> Result<T, ClientError>
where
    F: Future<Output = Result<T, ClientError>>,
{
    let mut attempts = 0_u32;
    loop {
        let error = match send().await {
            Err(ClientError::Unavailable(error)) => error,
            result => return result,
        };
        let left = lease_expires_at.millis() - gridops_core::now_millis();
        if left <= 0 {
            return Err(ClientError::Unavailable(error));
        }
        let delay = backoff(attempts).min(Duration::from_millis(left.unsigned_abs()));
        attempts = attempts.saturating_add(1);
        tracing::warn!(
            %error,
            ?delay,
            attempts,
            "GridOps couldn't take the {request}; resending it"
        );
        tokio::time::sleep(delay).await;
    }
}

fn new_id<T: TryFrom<Uuid>>() -> Result<T, ClientError> {
    T::try_from(Uuid::new_v4()).map_err(|_| ClientError::Unavailable("nil identifier".into()))
}

fn text(value: &str) -> Result<UpstreamText, ClientError> {
    UpstreamText::new(value).map_err(internal)
}

fn now() -> Result<WireTimestamp, ClientError> {
    WireTimestamp::from_millis(gridops_core::now_millis()).map_err(internal)
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn internal(error: impl std::fmt::Display) -> ClientError {
    ClientError::Unavailable(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake_reports_the_release_version_and_the_build_number() {
        assert!(AGENT_VERSION.starts_with(env!("CARGO_PKG_VERSION")));
        assert!(
            AGENT_VERSION.ends_with(&format!(
                "+build.{}",
                gridops_core::build_info::BUILD_NUMBER
            )),
            "{AGENT_VERSION} lacks the build number"
        );
        assert!(
            text(AGENT_VERSION).is_ok(),
            "the fleet protocol refuses {AGENT_VERSION}"
        );
    }
}
