//! The cache-gate checker (#344): which steps of a repository's workflows and
//! composite actions would save or restore a GitHub Actions cache on a
//! `GridOps` host with the host package cache, and the live concerns of the
//! daily scan's latest results.
//!
//! The rules are playbook's shared rule set (`workflow/cache-gate/rules.md`),
//! vendored byte for byte in `testdata/cache-gate/` with its fixtures and
//! expected findings; both checkers must give exactly `expected.json` there.
//! Files are parsed as YAML (`yaml-rust2`: YAML 1.2, mappings in document
//! order), never matched with regexes over raw text.
//!
//! Pure: no I/O, no clock. The reconciler's scan (`cache_gate_scan`) reads
//! the files from GitHub, runs [`check`] and stores the result; the API maps
//! the stored rows to concerns with [`concerns`].

use std::collections::HashMap;
use std::fmt;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::Marker;
use yaml_rust2::{Yaml, YamlLoader};

use crate::fleet_health::{Concern, ConcernSubject, Severity};

/// The largest file the checker parses. A workflow is a few kilobytes; a
/// larger file is a parse error of its own rather than a long parse.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

/// The most nodes a file's aliases may expand to. The parser copies an
/// alias's anchored node, so nested aliases grow a small file exponentially
/// ("billion laughs"); a file past this is a parse error.
const MAX_ALIAS_NODES: u64 = 100_000;

/// The `rule` of a stored parse-error row (A's warning 3 on #344).
pub const PARSE_ERROR_RULE: &str = "parse-error";

/// The job name a composite action's findings carry.
const COMPOSITE_JOB: &str = "(composite)";

/// The gate, with whitespace removed and `"` read as `'`.
const GATE: &str = "env.GRIDOPS_HOST_CACHE!='on'";

/// One rule of `rules.md`. Ordered as the report sorts a step's findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// An ungated cache.
    Cg1,
    /// setup-node's package-manager cache left on.
    Cg2,
    /// A gate with no detect step before it.
    Cg3,
}

impl Rule {
    /// The rule's id, as `rules.md` and the stored rows name it.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Cg1 => "CG1",
            Self::Cg2 => "CG2",
            Self::Cg3 => "CG3",
        }
    }

    /// What the rule fires on, for a concern's title.
    fn summary(self) -> &'static str {
        match self {
            Self::Cg1 => "an ungated GitHub Actions cache",
            Self::Cg2 => "setup-node's package-manager cache left on",
            Self::Cg3 => "a cache gate read before its detect step",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [Self::Cg1, Self::Cg2, Self::Cg3]
            .into_iter()
            .find(|rule| rule.id() == id)
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

/// One finding: `rule` fired on step `step` (0-based) of job `job` in `file`.
/// `message` is the rule's message from `rules.md`, filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub job: String,
    pub step: usize,
    pub rule: Rule,
    pub message: String,
}

/// A scanned file that could not be parsed, and the parser's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub file: String,
    pub message: String,
}

/// What [`check`] found in a repository's files: the findings sorted by file,
/// job (in document order), step, then rule, as `rules.md` says; and one
/// parse error per scanned file that could not be parsed, by file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub parse_errors: Vec<ParseError>,
}

/// Checks a repository's files, given as (path from the repository root
/// with `/` separators, bytes). It picks the scanned files itself:
/// `.github/workflows/*.yml|yaml`, and `.github/actions/**/action.yml|yaml`
/// whose `runs.using` is `composite`. Any other file is ignored.
#[must_use]
pub fn check(files: &[(String, Vec<u8>)]) -> Report {
    let mut scanned: Vec<(&str, &[u8], Kind)> = files
        .iter()
        .filter_map(|(path, bytes)| Some((path.as_str(), bytes.as_slice(), kind(path)?)))
        .collect();
    scanned.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let mut report = Report::default();
    for (file, bytes, kind) in scanned {
        let document = match parse(bytes) {
            Ok(document) => document,
            Err(message) => {
                report.parse_errors.push(ParseError {
                    file: file.to_owned(),
                    message,
                });
                continue;
            }
        };
        let Some(document) = document else {
            continue;
        };
        match kind {
            Kind::Workflow => {
                let Some(jobs) = document["jobs"].as_hash() else {
                    continue;
                };
                for (name, job) in jobs {
                    // A job that calls a reusable workflow has no steps.
                    if !job["uses"].is_badvalue() {
                        continue;
                    }
                    let Some(steps) = job["steps"].as_vec() else {
                        continue;
                    };
                    let name = scalar(name).unwrap_or_default();
                    check_steps(file, &name, steps, &mut report.findings);
                }
            }
            Kind::Action => {
                let runs = &document["runs"];
                let composite = scalar(&runs["using"])
                    .is_some_and(|using| using.trim().eq_ignore_ascii_case("composite"));
                if let Some(steps) = runs["steps"].as_vec().filter(|_| composite) {
                    check_steps(file, COMPOSITE_JOB, steps, &mut report.findings);
                }
            }
        }
    }
    report
}

/// A file too large for the checker to read, as [`check`] reports it: for a
/// caller that skips fetching such a file.
#[must_use]
pub fn too_large(file: &str, bytes: u64) -> ParseError {
    ParseError {
        file: file.to_owned(),
        message: too_large_message(bytes),
    }
}

fn too_large_message(bytes: u64) -> String {
    format!("the file is {bytes} bytes, over the {MAX_FILE_BYTES} the cache-gate checker reads")
}

/// Whether `path` is a scanned file: a workflow directly under
/// `.github/workflows/`, or an action metadata file anywhere under
/// `.github/actions/`.
#[must_use]
pub fn is_scanned(path: &str) -> bool {
    kind(path).is_some()
}

#[derive(Clone, Copy)]
enum Kind {
    Workflow,
    Action,
}

fn kind(path: &str) -> Option<Kind> {
    if let Some(name) = path.strip_prefix(".github/workflows/") {
        // As `rules.md` names them: `*.yml` and `*.yaml`, as written.
        let workflow = !name.contains('/')
            && std::path::Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "yml" || extension == "yaml");
        return workflow.then_some(Kind::Workflow);
    }
    let rest = path.strip_prefix(".github/actions/")?;
    let name = rest.rsplit('/').next().unwrap_or(rest);
    matches!(name, "action.yml" | "action.yaml").then_some(Kind::Action)
}

/// The file's first YAML document (`None` for an empty file), or why it
/// could not be parsed.
fn parse(bytes: &[u8]) -> Result<Option<Yaml>, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(too_large_message(bytes.len() as u64));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|error| format!("the file is not UTF-8 text: {error}"))?;
    let mut expansion = Expansion::default();
    Parser::new_from_str(text)
        .load(&mut expansion, true)
        .map_err(|error| error.to_string())?;
    if expansion.over {
        return Err(format!(
            "its aliases expand to over {MAX_ALIAS_NODES} nodes, more than the cache-gate checker reads"
        ));
    }
    let documents = YamlLoader::load_from_str(text).map_err(|error| error.to_string())?;
    Ok(documents.into_iter().next())
}

/// Counts the nodes a file's aliases expand to, before the loader copies
/// them: each anchor's size, and the running total of every alias's.
#[derive(Default)]
struct Expansion {
    /// The open sequences and mappings: (anchor id, nodes so far).
    open: Vec<(usize, u64)>,
    /// Each anchor's size in nodes, its own aliases expanded.
    anchors: HashMap<usize, u64>,
    /// Nodes added by aliases so far.
    expanded: u64,
    over: bool,
}

impl Expansion {
    fn add(&mut self, nodes: u64) {
        if let Some((_, size)) = self.open.last_mut() {
            *size = size.saturating_add(nodes);
        }
    }
}

impl MarkedEventReceiver for Expansion {
    fn on_event(&mut self, event: Event, _mark: Marker) {
        match event {
            Event::Scalar(_, _, anchor, _) => {
                if anchor > 0 {
                    self.anchors.insert(anchor, 1);
                }
                self.add(1);
            }
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                self.open.push((anchor, 1));
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some((anchor, size)) = self.open.pop() {
                    if anchor > 0 {
                        self.anchors.insert(anchor, size);
                    }
                    self.add(size);
                }
            }
            Event::Alias(anchor) => {
                let size = self.anchors.get(&anchor).copied().unwrap_or(1);
                self.expanded = self.expanded.saturating_add(size);
                self.over |= self.expanded > MAX_ALIAS_NODES;
                self.add(size);
            }
            Event::Nothing
            | Event::StreamStart
            | Event::StreamEnd
            | Event::DocumentStart
            | Event::DocumentEnd => {}
        }
    }
}

/// A scalar's text as the workflow would see it: a string, a number or a
/// boolean as written (`false`), and null as empty. `None` for a sequence
/// or mapping.
fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        Yaml::Null => Some(String::new()),
        Yaml::Array(_) | Yaml::Hash(_) | Yaml::Alias(_) | Yaml::BadValue => None,
    }
}

/// Whether `text` contains the gate, whatever its whitespace and quotes.
fn has_gate(text: &str) -> bool {
    let normalized: String = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .map(|character| if character == '"' { '\'' } else { character })
        .collect();
    normalized.contains(GATE)
}

/// Whether a value is off: `false` in any case.
fn is_false(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("false")
}

/// A step's `with` input `name` (input names are case-insensitive), as text.
fn input(step: &Yaml, name: &str) -> Option<String> {
    step["with"]
        .as_hash()?
        .iter()
        .find(|(key, _)| scalar(key).is_some_and(|key| key.trim().eq_ignore_ascii_case(name)))
        .map(|(_, value)| scalar(value).unwrap_or_default())
}

/// The action a `uses` names, and its major version: `None` for a ref that
/// is not `vN` or `vN.x.y` (a SHA, a branch), which counts as the newest.
struct Action {
    name: String,
    major: Option<u32>,
}

fn action(uses: &str) -> Option<Action> {
    let text = uses.trim();
    // A trailing comment starts after whitespace; a `uses` has none of its own.
    let text = text.split(char::is_whitespace).next().unwrap_or(text);
    let text = text.trim_matches(|character| character == '"' || character == '\'');
    let (name, reference) = text.split_once('@')?;
    Some(Action {
        name: name.to_ascii_lowercase(),
        major: major_version(reference),
    })
}

fn major_version(reference: &str) -> Option<u32> {
    let mut parts = reference.strip_prefix('v')?.split('.');
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let major = parts.next().filter(|part| digits(part))?.parse().ok()?;
    parts.all(digits).then_some(major)
}

/// Whether a step is a detect step: its `run` writes `GRIDOPS_HOST_CACHE=`
/// to `$GITHUB_ENV`.
fn is_detect_step(step: &Yaml) -> bool {
    scalar(&step["run"])
        .is_some_and(|run| run.contains("GRIDOPS_HOST_CACHE=") && run.contains("GITHUB_ENV"))
}

/// The findings of one job's steps, in step order and rule order.
fn check_steps(file: &str, job: &str, steps: &[Yaml], findings: &mut Vec<Finding>) {
    // A composite actions steps inherit the calling jobs environment, so
    // its detect step is in the calling workflow: CG3 does not apply inside
    // it (rules.md, fixture good-composite-gated-no-detect).
    let mut detected = job == COMPOSITE_JOB;
    for (index, step) in steps.iter().enumerate() {
        if step.as_hash().is_none() {
            continue;
        }
        let condition = scalar(&step["if"]);
        let mut fired: Vec<(Rule, Option<String>)> = Vec::new();

        // CG3: the gate, in an input or the `if`, before any detect step.
        let gated = condition.as_deref().is_some_and(has_gate)
            || step["with"].as_hash().is_some_and(|inputs| {
                inputs
                    .values()
                    .filter_map(scalar)
                    .any(|value| has_gate(&value))
            });
        if gated && !detected {
            fired.push((Rule::Cg3, None));
        }

        if let Some(action) = scalar(&step["uses"]).as_deref().and_then(action) {
            match action.name.as_str() {
                "actions/setup-node"
                | "actions/setup-python"
                | "actions/setup-java"
                | "actions/setup-go" => match input(step, "cache") {
                    Some(cache) => {
                        if !cache.trim().is_empty() && !is_false(&cache) && !has_gate(&cache) {
                            fired.push((Rule::Cg1, Some(cache.trim().to_owned())));
                        }
                    }
                    // setup-go v4+ caches by default; its default is `true`.
                    None if action.name == "actions/setup-go"
                        && action.major.is_none_or(|major| major >= 4) =>
                    {
                        fired.push((Rule::Cg1, Some("true".to_owned())));
                    }
                    None => {}
                },
                "actions/cache" | "actions/cache/restore" | "actions/cache/save"
                    if !condition.as_deref().is_some_and(has_gate) =>
                {
                    fired.push((Rule::Cg1, None));
                }
                _ => {}
            }
            if action.name == "actions/setup-node" {
                let on = match input(step, "package-manager-cache") {
                    // v5+ turns it on when it is left out.
                    None => action.major.is_none_or(|major| major >= 5),
                    Some(value) => !is_false(&value) && !has_gate(&value),
                };
                if on {
                    fired.push((Rule::Cg2, None));
                }
            }
        }

        fired.sort_by_key(|(rule, _)| *rule);
        for (rule, cache) in fired {
            findings.push(Finding {
                file: file.to_owned(),
                job: job.to_owned(),
                step: index,
                rule,
                message: message(rule, file, job, index, cache.as_deref()),
            });
        }
        // Only a later step can read what this one writes.
        detected |= is_detect_step(step);
    }
}

/// The rule's message from `rules.md`, filled in. CG1's `<cache>` is the
/// step's own cache value (setup-go's default `true` when it has none);
/// `actions/cache` has none, and its fix is the `if:` the message gives, so
/// the slot stays as `rules.md` writes it.
fn message(rule: Rule, file: &str, job: &str, step: usize, cache: Option<&str>) -> String {
    match rule {
        Rule::Cg1 => format!(
            "CG1 {file} job {job} step {step}: a GitHub Actions cache that is not off on GridOps hosts with the host package cache. Add the detect step before it and gate the cache: cache: ${{{{ env.GRIDOPS_HOST_CACHE != 'on' && '{}' || '' }}}} (for actions/cache: if: ${{{{ env.GRIDOPS_HOST_CACHE != 'on' }}}}).",
            cache.unwrap_or("<cache>")
        ),
        Rule::Cg2 => format!(
            "CG2 {file} job {job} step {step}: setup-node turns its package-manager cache on (v5+ does when package-manager-cache is left out). Set package-manager-cache: ${{{{ env.GRIDOPS_HOST_CACHE != 'on' }}}}, or false."
        ),
        Rule::Cg3 => format!(
            "CG3 {file} job {job} step {step}: reads env.GRIDOPS_HOST_CACHE before any detect step in this job wrote it, so the gate is always open. Add the detect step earlier in the same job: run: echo \"GRIDOPS_HOST_CACHE=${{GRIDOPS_HOST_CACHE:-off}}\" >> \"$GITHUB_ENV\"."
        ),
    }
}

/// One stored finding of a repository's latest scan (`cache_gate_findings`
/// joined to the repository's `full_name`). A parse error is a row with rule
/// [`PARSE_ERROR_RULE`], no job or step, and the parser's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFinding {
    /// `owner/repo`.
    pub repository: String,
    pub file: String,
    pub job: Option<String>,
    pub step: Option<i64>,
    pub rule: String,
    /// The checker's rendered message (or the parser's).
    pub message: String,
    /// When a scan first found it (epoch ms), kept while it persists.
    pub first_seen_at: i64,
}

/// A repository whose latest scan could not read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unscanned {
    /// `owner/repo`.
    pub repository: String,
    pub reason: String,
    /// When the scans started failing to read it (epoch ms).
    pub since: i64,
}

/// The live concerns of the latest scan's rows, one per row, about the
/// fleet and with no link:
/// - a finding: `cache-gate:<owner>/<repo>:<file>:<job>:<step>:<rule>`, a
///   warning, whose detail is the rule's message (the fix);
/// - a parse error: `cache-gate-parse-error:<owner>/<repo>:<file>`, a
///   warning;
/// - a repository that could not be scanned:
///   `cache-gate-unscanned:<owner>/<repo>`, info, with the reason.
#[must_use]
pub fn concerns(findings: &[StoredFinding], unscanned: &[Unscanned]) -> Vec<Concern> {
    let found = findings.iter().map(|finding| {
        let repository = &finding.repository;
        let file = &finding.file;
        if finding.rule == PARSE_ERROR_RULE {
            return Concern {
                key: format!("cache-gate-parse-error:{repository}:{file}"),
                severity: Severity::Warning,
                title: format!("{repository}: {file} could not be checked for ungated caches"),
                detail: format!(
                    "The cache-gate scan could not parse {file} as YAML, so its caches are unchecked: {}",
                    finding.message
                ),
                subject: ConcernSubject::Fleet,
                link: None,
                since: Some(finding.first_seen_at),
            };
        }
        let job = finding.job.as_deref().unwrap_or_default();
        let step = finding.step.map(|step| step.to_string()).unwrap_or_default();
        let rule = &finding.rule;
        let summary = Rule::from_id(rule).map_or("a cache-gate finding", Rule::summary);
        Concern {
            key: format!("cache-gate:{repository}:{file}:{job}:{step}:{rule}"),
            severity: Severity::Warning,
            title: format!("{repository}: {rule}, {summary}"),
            detail: finding.message.clone(),
            subject: ConcernSubject::Fleet,
            link: None,
            since: Some(finding.first_seen_at),
        }
    });
    let unreadable = unscanned.iter().map(|row| {
        let repository = &row.repository;
        Concern {
            key: format!("cache-gate-unscanned:{repository}"),
            severity: Severity::Info,
            title: format!("{repository} could not be scanned for ungated caches"),
            detail: format!(
                "The daily cache-gate scan could not read {repository}'s workflows: {}",
                row.reason
            ),
            subject: ConcernSubject::Fleet,
            link: None,
            since: Some(row.since),
        }
    });
    found.chain(unreadable).collect()
}
