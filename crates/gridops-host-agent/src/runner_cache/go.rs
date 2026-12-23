//! The Go prefetch of the runner cache (#378), with `GRIDOPS_AGENT_GO_PREFETCH=on`: the Go
//! versions jobs ask for are fetched into the tool store, so `actions/setup-go` finds them in its
//! tool cache instead of downloading them over the host's uplink.
//!
//! What jobs ask for is read at Cleanup from the job's own checkouts, for a runner that shares the
//! Docker socket (its work folder is a host folder): each `<work folder>/<name>/<name>` holding a
//! `go.mod` (its `go` and `toolchain` lines) or workflows under `.github/workflows/` (each literal
//! `go-version:` value, or each value of a `[ ... ]` list). A job cancelled while `setup-go` was
//! still downloading is read too: its checkout is there, though nothing reached its tool cache to
//! harvest. Each version spec is recorded in `go-requests` with when it was last seen; one not
//! seen for [`REQUEST_KEPT_FOR`] is dropped. The read is bounded: the files are job-controlled.
//!
//! A round, every [`ROUND_INTERVAL`], takes the recorded specs the store does not satisfy for the
//! host's arch (an exact `1.27.1` needs that unit; `1.27` or `1.27.x` needs any `1.27.*` unit, as
//! `setup-go` looks in its tool cache), resolves them against go.dev's release list (stable
//! releases only; an exact spec to itself, any other to the newest matching patch), downloads each
//! archive from Google's download server, checks its size and SHA-256 against the list, extracts
//! it, and stores its `go/` folder as the unit `go/<version>/<arch>` through the harvest, the only
//! code that writes the store. That is the tree `setup-go` itself caches from Go's own archive.
//! The list is read at most every [`LIST_MAX_AGE`]; after a failure the list, or that version, is
//! not tried again for [`BACK_OFF`]. A version whose extracted tree would take the cache past 90% of
//! its limit, the level the hourly pass evicts down to, is not fetched (and backs off), so the
//! prefetch never stores what the next pass evicts.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::{self, Write as _},
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::{MARKER, RunnerCache, TOOL_EXPIRES_AFTER};
use crate::tree::{children, file_name, hex, is_real_dir, remove_tree, tree_bytes};

/// How often `main.rs` runs a round.
pub const ROUND_INTERVAL: Duration = Duration::from_mins(15);
/// Go's release list, every release with its files and their SHA-256.
const RELEASES: &str = "https://go.dev/dl/?mode=json&include=all";
/// Where Go's archives are downloaded from, by file name.
const DOWNLOADS: &str = "https://dl.google.com/go";
/// The tool's name in the store, as `setup-go` caches it.
const TOOL: &str = "go";
/// The file of recorded requests, in the cache's folder.
const REQUESTS: &str = "go-requests";
/// A request not seen again for this long is dropped: as long as a stored unit lives.
pub const REQUEST_KEPT_FOR: Duration = TOOL_EXPIRES_AFTER;
/// The most requests kept; past it the ones seen longest ago are dropped.
const MAX_REQUESTS: usize = 64;
/// The most checkouts one Cleanup reads.
const MAX_CHECKOUTS: usize = 16;
/// The most workflow files read from one checkout.
const MAX_WORKFLOWS: usize = 64;
/// The most of one `go.mod` or workflow file that is read.
pub(crate) const MAX_FILE_BYTES: u64 = 256 * 1024;
/// The most files [`requested_specs`] reads of one work folder.
pub(crate) const MAX_FILES: usize = MAX_CHECKOUTS * (1 + MAX_WORKFLOWS);
/// The most of the release list that is read. The real one is a few MB.
const MAX_LIST_BYTES: usize = 32 * 1024 * 1024;
/// The largest archive downloaded. Go's are about 70 MB.
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// How long a read release list is used.
const LIST_MAX_AGE: Duration = Duration::from_hours(6);
/// After a failure, how long until the same list read or download is tried again.
const BACK_OFF: Duration = Duration::from_hours(1);
/// The longest one archive's download may take: the machines this is for have a slow uplink.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(60);
/// The longest the list's read may take.
const LIST_TIMEOUT: Duration = Duration::from_mins(2);
/// The longest one archive's extraction may take.
const EXTRACT_TIMEOUT: Duration = Duration::from_mins(10);
/// What an extracted Go tree weighs against its archive, about 3.5 times; rounded up.
const EXTRACTED_PER_ARCHIVE_BYTE: u64 = 4;

/// Whether `GRIDOPS_AGENT_GO_PREFETCH` turns the prefetch on: only the exact value `on` does. It
/// needs the runner cache on; `main.rs` warns when it is not.
pub fn prefetch_enabled(value: Option<&str>) -> bool {
    value == Some("on")
}

/// A Go version a job asks for: `1.27.1` exactly, or any patch of `1.27`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GoSpec {
    major: u32,
    minor: u32,
    patch: Option<u32>,
}

impl GoSpec {
    /// The spec in `text`: `1.27`, `1.27.x`, `1.27.1`, each with an optional leading `go` or `v`.
    /// Anything else (a range, `stable`, a release candidate, an expression) is no spec.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text
            .strip_prefix("go")
            .or_else(|| text.strip_prefix('v'))
            .unwrap_or(text);
        let mut parts = text.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = match parts.next() {
            None | Some("x" | "X" | "*") => None,
            Some(patch) => Some(number(patch)?),
        };
        (parts.next().is_none() && major >= 1).then_some(Self {
            major,
            minor,
            patch,
        })
    }

    /// Whether `version` satisfies this spec.
    fn matches(self, version: GoVersion) -> bool {
        self.major == version.major
            && self.minor == version.minor
            && self.patch.is_none_or(|patch| patch == version.patch)
    }
}

impl fmt::Display for GoSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.patch {
            Some(patch) => write!(f, "{}.{}.{patch}", self.major, self.minor),
            None => write!(f, "{}.{}", self.major, self.minor),
        }
    }
}

/// A released Go version, named as `setup-go` names it in its tool cache: `1.27.1`, and `1.20.0`
/// for the release Go calls `go1.20`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GoVersion {
    major: u32,
    minor: u32,
    patch: u32,
}

impl GoVersion {
    /// The version in a store folder's name or a release's name (`go1.27.1`, `go1.20`).
    pub fn parse(text: &str) -> Option<Self> {
        let spec = GoSpec::parse(text)?;
        let mut parts = text.trim().trim_start_matches("go").split('.');
        // `1.27.x` parses as a spec but is no version.
        let explicit = parts.nth(2).is_none_or(|patch| number(patch).is_some());
        explicit.then_some(Self {
            major: spec.major,
            minor: spec.minor,
            patch: spec.patch.unwrap_or(0),
        })
    }
}

impl fmt::Display for GoVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A decimal number of at most 4 digits, so no part is ever huge.
fn number(text: &str) -> Option<u32> {
    (!text.is_empty() && text.len() <= 4 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The specs in a `go.mod`: its `go` line and its `toolchain` line.
pub fn specs_in_go_mod(text: &str) -> Vec<GoSpec> {
    text.lines()
        .filter_map(|line| {
            let line = line.split("//").next().unwrap_or_default().trim();
            let (word, value) = line.split_once(char::is_whitespace)?;
            match word {
                "go" | "toolchain" => GoSpec::parse(value),
                _ => None,
            }
        })
        .collect()
}

/// The specs a workflow's `go-version:` inputs name: a literal value, quoted or not, or each
/// value of a `[ ... ]` list on the same line. An expression names none.
pub fn specs_in_workflow(text: &str) -> Vec<GoSpec> {
    let mut specs = Vec::new();
    for line in text.lines() {
        let Some((_, value)) = line.split_once("go-version:") else {
            continue;
        };
        let value = value.split(" #").next().unwrap_or_default().trim();
        let value = value
            .strip_prefix('[')
            .and_then(|list| list.strip_suffix(']'))
            .unwrap_or(value);
        specs.extend(
            value
                .split(',')
                .filter_map(|item| GoSpec::parse(item.trim().trim_matches(['\'', '"']))),
        );
    }
    specs
}

/// Every spec the checkouts in a runner's work folder ask for, each once: `<work>/<name>/<name>`
/// for each `<name>` not starting with `_` (the runner's own `_tool`, `_temp`, ...). Folders only,
/// never through a link; at most [`MAX_CHECKOUTS`] checkouts, [`MAX_WORKFLOWS`] workflows each,
/// [`MAX_FILE_BYTES`] of each file and [`MAX_REQUESTS`] specs.
pub fn requested_specs(work: &Path) -> Vec<GoSpec> {
    let mut specs = Vec::new();
    let checkouts = children(work)
        .into_iter()
        .filter(|repo| {
            is_real_dir(repo) && file_name(repo).is_some_and(|name| !name.starts_with('_'))
        })
        .flat_map(|repo| {
            children(&repo)
                .into_iter()
                .filter(|checkout| is_real_dir(checkout))
        })
        .take(MAX_CHECKOUTS);
    for checkout in checkouts {
        if let Some(text) = read_small(&checkout.join("go.mod")) {
            specs.extend(specs_in_go_mod(&text));
        }
        let workflows = checkout.join(".github").join("workflows");
        if !is_real_dir(&workflows) {
            continue;
        }
        let files = children(&workflows)
            .into_iter()
            .filter(|file| {
                file.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("yml") || extension.eq_ignore_ascii_case("yaml")
                })
            })
            .take(MAX_WORKFLOWS);
        for file in files {
            if let Some(text) = read_small(&file) {
                specs.extend(specs_in_workflow(&text));
            }
        }
    }
    let mut seen = Vec::new();
    for spec in specs {
        if !seen.contains(&spec) && seen.len() < MAX_REQUESTS {
            seen.push(spec);
        }
    }
    seen
}

/// A regular file's text, at most [`MAX_FILE_BYTES`] of it, never through a link.
fn read_small(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_FILE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The recorded requests: each spec with when it was last seen, in seconds since the epoch.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Requests(BTreeMap<GoSpec, u64>);

impl Requests {
    /// The requests in `go-requests`: one `<spec> <seconds>` per line. A line that does not parse
    /// is dropped.
    pub fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|line| {
                    let (spec, seen) = line.split_once(' ')?;
                    Some((GoSpec::parse(spec)?, seen.trim().parse().ok()?))
                })
                .collect(),
        )
    }

    /// The file's text.
    pub fn render(&self) -> String {
        self.0.iter().fold(String::new(), |mut text, (spec, seen)| {
            let _ = writeln!(text, "{spec} {seen}");
            text
        })
    }

    /// Records `specs` as seen at `now`, drops what was not seen for [`REQUEST_KEPT_FOR`], and
    /// keeps the [`MAX_REQUESTS`] seen last.
    pub fn record(&mut self, specs: &[GoSpec], now: u64) {
        for spec in specs {
            self.0.insert(*spec, now);
        }
        self.0
            .retain(|_, seen| now.saturating_sub(*seen) < REQUEST_KEPT_FOR.as_secs());
        while self.0.len() > MAX_REQUESTS {
            let oldest = self
                .0
                .iter()
                .min_by_key(|(_, seen)| **seen)
                .map(|(spec, _)| *spec);
            if let Some(oldest) = oldest {
                self.0.remove(&oldest);
            }
        }
    }

    /// The specs seen within [`REQUEST_KEPT_FOR`] of `now`.
    pub fn recent(&self, now: u64) -> Vec<GoSpec> {
        self.0
            .iter()
            .filter(|(_, seen)| now.saturating_sub(**seen) < REQUEST_KEPT_FOR.as_secs())
            .map(|(spec, _)| *spec)
            .collect()
    }
}

/// One stable release's archive for the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoRelease {
    pub version: GoVersion,
    filename: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct ListedRelease {
    version: String,
    stable: bool,
    files: Vec<ListedFile>,
}

#[derive(Deserialize)]
struct ListedFile {
    filename: String,
    os: String,
    arch: String,
    sha256: String,
    size: u64,
    kind: String,
}

/// Go's name of an arch, from Node's (the store's).
pub fn go_arch(node_arch: &str) -> Option<&'static str> {
    match node_arch {
        "x64" => Some("amd64"),
        "arm64" => Some("arm64"),
        _ => None,
    }
}

/// The stable releases in go.dev's list that have a Linux archive for `go_arch`. A file whose
/// name, SHA-256 or size does not look right is skipped, so nothing odd ever becomes a path.
pub fn parse_releases(json: &[u8], go_arch: &str) -> Result<Vec<GoRelease>> {
    let listed: Vec<ListedRelease> =
        serde_json::from_slice(json).context("go.dev's release list is not the expected JSON")?;
    Ok(listed
        .into_iter()
        .filter(|release| release.stable)
        .filter_map(|release| {
            let version = GoVersion::parse(&release.version)?;
            let file = release.files.into_iter().find(|file| {
                file.os == "linux" && file.arch == go_arch && file.kind == "archive"
            })?;
            let name_ok = file.filename == format!("{}.linux-{go_arch}.tar.gz", release.version);
            let sha_ok = file.sha256.len() == 64
                && file
                    .sha256
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            (name_ok && sha_ok && file.size > 0 && file.size <= MAX_ARCHIVE_BYTES).then_some(
                GoRelease {
                    version,
                    filename: file.filename,
                    sha256: file.sha256,
                    size: file.size,
                },
            )
        })
        .collect())
}

/// The specs `held` does not satisfy.
pub fn unsatisfied(specs: &[GoSpec], held: &[GoVersion]) -> Vec<GoSpec> {
    specs
        .iter()
        .copied()
        .filter(|spec| !held.iter().any(|version| spec.matches(*version)))
        .collect()
}

/// The releases to fetch for the specs `held` does not satisfy, each once: an exact spec's own
/// release first, then, for each other spec still unsatisfied by those, its newest matching
/// release. A spec no stable release matches gets none.
pub fn targets<'a>(
    specs: &[GoSpec],
    held: &[GoVersion],
    releases: &'a [GoRelease],
) -> Vec<&'a GoRelease> {
    let wanted = unsatisfied(specs, held);
    let mut chosen: Vec<&GoRelease> = Vec::new();
    let exact = wanted.iter().filter(|spec| spec.patch.is_some());
    let ranges = wanted.iter().filter(|spec| spec.patch.is_none());
    for spec in exact.chain(ranges) {
        let planned = chosen.iter().any(|release| spec.matches(release.version));
        if planned {
            continue;
        }
        let newest = releases
            .iter()
            .filter(|release| spec.matches(release.version))
            .max_by_key(|release| release.version);
        if let Some(release) = newest {
            chosen.push(release);
        }
    }
    chosen
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The requests of Go versions.
impl RunnerCache {
    fn go_requests_file(&self) -> PathBuf {
        self.root.join(REQUESTS)
    }

    /// This cache with the Go prefetch on or off. Off, the default, Cleanup reads no checkout and
    /// writes no `go-requests`. `main.rs` sets it from `GRIDOPS_AGENT_GO_PREFETCH` before the
    /// runtime gets the cache.
    #[must_use]
    pub fn with_go_prefetch(mut self, on: bool) -> Self {
        self.go_prefetch = on;
        self
    }

    /// Whether [`Self::record_go_requests`] reads anything.
    pub(crate) fn reads_go_versions(&self) -> bool {
        self.go_prefetch
    }

    /// Records the Go versions the checkouts in a cleaned-up runner's work folder ask for
    /// ([`requested_specs`]), when the Go prefetch is on. Answers how many specs it found: none,
    /// reading nothing, with the prefetch off.
    pub async fn record_go_requests(&self, work: &Path) -> Result<usize> {
        if !self.go_prefetch {
            return Ok(0);
        }
        let (work, file, lock) = (
            work.to_path_buf(),
            self.go_requests_file(),
            Arc::clone(&self.go_requests),
        );
        tokio::task::spawn_blocking(move || {
            let specs = requested_specs(&work);
            if specs.is_empty() {
                return Ok(0);
            }
            let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut requests = Requests::parse(&fs::read_to_string(&file).unwrap_or_default());
            requests.record(&specs, now_seconds());
            write_replacing(&file, requests.render().as_bytes())
                .with_context(|| format!("writing {}", file.display()))?;
            Ok(specs.len())
        })
        .await
        .context("the request recording stopped")?
    }

    /// The specs recorded within [`REQUEST_KEPT_FOR`].
    pub fn go_requests(&self) -> Vec<GoSpec> {
        let _held = self
            .go_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Requests::parse(&fs::read_to_string(self.go_requests_file()).unwrap_or_default())
            .recent(now_seconds())
    }

    /// Whether a unit of about `bytes` fits under 90% of the cache's limit beside what the
    /// counted folders (`actions/`, `tools/store/`) hold: the level the hourly pass evicts down
    /// to, so a prefetch never stores what the next pass would evict and the round fetch again.
    fn fits(&self, bytes: u64) -> bool {
        let (actions, store) = (self.actions(), self.store());
        let used = tree_bytes(&actions).saturating_add(tree_bytes(&store));
        used.saturating_add(bytes) <= self.max_bytes - self.max_bytes / 10
    }

    /// The Go versions the store holds for the host's arch, with their manifests.
    pub fn held_go_versions(&self) -> Vec<GoVersion> {
        let arch = crate::probe::architecture_name();
        self.store_entries()
            .into_iter()
            .filter(|unit| {
                unit.tool == TOOL
                    && unit.arch == arch
                    && fs::symlink_metadata(&unit.manifest).is_ok_and(|metadata| metadata.is_file())
            })
            .filter_map(|unit| GoVersion::parse(&unit.version))
            .collect()
    }
}

/// Writes `path` whole: a sibling temporary file renamed over it.
fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("new");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// The Go prefetch of one agent's runner cache. Clones share the state: the release list last
/// read and the back-offs.
#[derive(Clone)]
pub struct GoPrefetch {
    cache: RunnerCache,
    releases: String,
    downloads: String,
    state: Arc<StdMutex<State>>,
}

#[derive(Default)]
struct State {
    list: Option<(Instant, Vec<GoRelease>)>,
    list_failed: Option<Instant>,
    failed: HashMap<GoVersion, Instant>,
}

impl GoPrefetch {
    pub fn new(cache: RunnerCache) -> Self {
        Self {
            cache,
            releases: RELEASES.to_owned(),
            downloads: DOWNLOADS.to_owned(),
            state: Arc::default(),
        }
    }

    /// Another server than go.dev and Google's: the list at `<base>/dl/?mode=json&include=all`,
    /// the archives at `<base>/go/<file>`. For tests.
    #[must_use]
    pub fn with_base(mut self, base: &str) -> Self {
        let base = base.trim_end_matches('/');
        self.releases = format!("{base}/dl/?mode=json&include=all");
        self.downloads = format!("{base}/go");
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One round: fetches into the store each release the recorded requests need. Answers how
    /// many units it stored. A failed download is logged and that version backs off; a failed
    /// list read is the error.
    pub async fn round(&self) -> Result<usize> {
        let specs = self.cache.go_requests();
        let held = self.cache.held_go_versions();
        if unsatisfied(&specs, &held).is_empty() {
            return Ok(0);
        }
        let Some(arch) = go_arch(crate::probe::architecture_name()) else {
            return Ok(0);
        };
        let releases = self.releases(arch).await?;
        let mut stored = 0;
        for release in targets(&specs, &held, &releases) {
            let backing_off = self
                .state()
                .failed
                .get(&release.version)
                .is_some_and(|failed| failed.elapsed() < BACK_OFF);
            if backing_off {
                continue;
            }
            let extracted = release.size.saturating_mul(EXTRACTED_PER_ARCHIVE_BYTE);
            if !self.cache.fits(extracted) {
                tracing::warn!(
                    "Runner cache: not prefetching Go {}: about {} MB would take the cache past 90% of its limit, where the hourly pass evicts",
                    release.version,
                    extracted / (1024 * 1024)
                );
                self.state().failed.insert(release.version, Instant::now());
                continue;
            }
            match self.fetch(release).await {
                Ok(count) => {
                    stored += count;
                    tracing::info!(
                        "Runner cache: prefetched Go {} into the store, which a job asked for",
                        release.version
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        "Runner cache: could not prefetch Go {}, so it is not tried for an hour: {error:#}",
                        release.version
                    );
                    self.state().failed.insert(release.version, Instant::now());
                }
            }
        }
        Ok(stored)
    }

    /// The release list, read again when the last read is older than [`LIST_MAX_AGE`] and no
    /// failed read is within [`BACK_OFF`].
    async fn releases(&self, arch: &str) -> Result<Vec<GoRelease>> {
        {
            let state = self.state();
            if let Some((read, list)) = &state.list
                && read.elapsed() < LIST_MAX_AGE
            {
                return Ok(list.clone());
            }
            if state
                .list_failed
                .is_some_and(|failed| failed.elapsed() < BACK_OFF)
            {
                bail!("the last read of Go's release list failed less than an hour ago");
            }
        }
        match self.read_list(arch).await {
            Ok(list) => {
                self.state().list = Some((Instant::now(), list.clone()));
                Ok(list)
            }
            Err(error) => {
                self.state().list_failed = Some(Instant::now());
                Err(error)
            }
        }
    }

    async fn read_list(&self, arch: &str) -> Result<Vec<GoRelease>> {
        let url = checked_url(&self.releases)?;
        let mut response = client(LIST_TIMEOUT)?
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("reading {url}"))?;
        let status = response.status();
        ensure!(status.is_success(), "{url} answered {status}");
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("reading {url}"))?
        {
            ensure!(
                body.len() + chunk.len() <= MAX_LIST_BYTES,
                "{url} answered over {MAX_LIST_BYTES} bytes"
            );
            body.extend_from_slice(&chunk);
        }
        parse_releases(&body, arch)
    }

    /// Downloads `release` into a staging folder, checks it, extracts it and harvests it.
    async fn fetch(&self, release: &GoRelease) -> Result<usize> {
        let staging = self
            .cache
            .new_staging("go-prefetch")
            .context("creating a staging folder")?;
        let outcome = self.fetch_into(release, &staging).await;
        let _ = remove_tree(&staging).await;
        outcome
    }

    async fn fetch_into(&self, release: &GoRelease, staging: &Path) -> Result<usize> {
        let archive = staging.join(&release.filename);
        self.download(release, &archive).await?;
        let extracted = staging.join("extracted");
        fs::create_dir(&extracted).context("creating the extraction folder")?;
        extract(&archive, &extracted).await?;
        fs::remove_file(&archive).context("removing the archive")?;
        let go = extracted.join("go");
        let binary = go.join("bin").join("go");
        ensure!(
            is_real_dir(&go)
                && fs::symlink_metadata(&binary).is_ok_and(|metadata| metadata.is_file()),
            "the archive holds no go/bin/go"
        );
        let arch = crate::probe::architecture_name();
        let version = staging
            .join("tools")
            .join(TOOL)
            .join(release.version.to_string());
        fs::create_dir_all(&version).context("creating the tool cache folder")?;
        fs::rename(&go, version.join(arch)).context("moving the Go tree into place")?;
        fs::File::create(version.join(format!("{arch}{MARKER}"))).context("writing the marker")?;
        self.cache.harvest(&staging.join("tools")).await
    }

    async fn download(&self, release: &GoRelease, archive: &Path) -> Result<()> {
        let url = checked_url(&format!("{}/{}", self.downloads, release.filename))?;
        let mut response = client(DOWNLOAD_TIMEOUT)?
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("downloading {url}"))?;
        let status = response.status();
        ensure!(status.is_success(), "{url} answered {status}");
        let mut file = fs::File::create(archive).context("creating the archive file")?;
        let mut hash = Sha256::new();
        let mut size: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("downloading {url}"))?
        {
            size += chunk.len() as u64;
            ensure!(
                size <= release.size,
                "{url} is larger than the {} bytes Go's list gives",
                release.size
            );
            hash.update(&chunk);
            file.write_all(&chunk).context("writing the archive")?;
        }
        ensure!(
            size == release.size,
            "{url} is {size} bytes, not the {} Go's list gives",
            release.size
        );
        let sha256 = hex(&hash.finalize());
        ensure!(
            sha256 == release.sha256,
            "{url} has the SHA-256 {sha256}, not the {} Go's list gives",
            release.sha256
        );
        file.sync_all().context("writing the archive")?;
        Ok(())
    }
}

/// `text` as a URL when it is HTTPS, or HTTP to the loopback (tests).
fn checked_url(text: &str) -> Result<url::Url> {
    let url = url::Url::parse(text).with_context(|| format!("{text:?} is not a URL"))?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "{text:?} is not HTTPS"
    );
    Ok(url)
}

fn client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("GridOps host agent/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("creating the HTTP client")
}

/// Extracts the checked archive with `tar`, owned by the agent's user.
async fn extract(archive: &Path, into: &Path) -> Result<()> {
    let mut command = tokio::process::Command::new("tar");
    command
        .arg("--extract")
        .arg("--gzip")
        .arg("--no-same-owner")
        .arg("--file")
        .arg(archive)
        .arg("--directory")
        .arg(into)
        .kill_on_drop(true);
    let output = tokio::time::timeout(EXTRACT_TIMEOUT, command.output())
        .await
        .context("extracting the archive took too long")?
        .context("running tar")?;
    ensure!(
        output.status.success(),
        "tar failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
