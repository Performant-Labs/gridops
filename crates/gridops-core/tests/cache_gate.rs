//! #344 (a): the cache-gate checker and its concerns, against the shared rule
//! set vendored in `testdata/cache-gate/` (playbook's `workflow/cache-gate/`,
//! byte for byte).
//!
//! The contract these tests pin (`gridops_core::cache_gate`, pure, no I/O):
//! - `check(&files)`, with `files: Vec<(String, Vec<u8>)>` of (repository
//!   path, bytes), gives a `Report { findings, parse_errors }`:
//!   - `Finding { file: String, job: String, step, rule, message: String }`,
//!     `step` an integer (the 0-based index in the job's `steps`), `rule`
//!     printing as `CG1` / `CG2` / `CG3`, sorted as `rules.md` says;
//!   - `ParseError { file: String, message: String }`, one per unparsable
//!     file, the parser's message;
//! - `concerns(&findings, &unscanned) -> Vec<Concern>`, the pure mapping of
//!   the latest-scan rows (`StoredFinding`, `Unscanned`) to live concerns
//!   (brief, "Concern seam" (b) and (d); A's warnings 1 to 3).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use gridops_core::cache_gate::{MAX_FILE_BYTES, Report, StoredFinding, Unscanned, check, concerns};
use gridops_core::fleet_health::{Concern, ConcernSubject, Severity};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// One expected finding, as `expected.json` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    file: String,
    job: String,
    step: u64,
    rule: String,
}

fn rule_set() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/cache-gate")
}

fn expected() -> Result<BTreeMap<String, Vec<Expected>>> {
    let text = fs::read_to_string(rule_set().join("expected.json"))?;
    Ok(serde_json::from_str(&text)?)
}

/// Every file under `root`, relative to it with `/` separators, sorted.
fn files_under(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path.strip_prefix(root)?.to_path_buf());
            }
        }
    }
    found.sort();
    Ok(found)
}

fn slash_path(path: &Path) -> Result<String> {
    let parts = path
        .components()
        .map(|part| {
            part.as_os_str()
                .to_str()
                .map(ToOwned::to_owned)
                .context("a fixture path that is not UTF-8")
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(parts.join("/"))
}

/// A fixture case's repository tree, as the scan hands it to the checker.
fn case_files(case: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let root = rule_set().join("fixtures").join(case);
    files_under(&root)?
        .into_iter()
        .map(|path| Ok((slash_path(&path)?, fs::read(root.join(&path))?)))
        .collect()
}

fn found(report: &Report) -> Vec<Expected> {
    report
        .findings
        .iter()
        .map(|finding| Expected {
            file: finding.file.clone(),
            job: finding.job.clone(),
            step: u64::try_from(finding.step).unwrap_or(u64::MAX),
            rule: finding.rule.to_string(),
        })
        .collect()
}

/// Brief, Tests: "Fixture conformance". Every case in `fixtures/` gives
/// exactly its `expected.json` findings, in order, with no parse error; a
/// case missing from either side fails.
#[test]
fn every_fixture_case_gives_exactly_its_expected_findings() -> Result<()> {
    let expected = expected()?;
    let mut cases = BTreeSet::new();
    for entry in fs::read_dir(rule_set().join("fixtures"))? {
        let entry = entry?;
        if entry.path().is_dir() {
            cases.insert(
                entry
                    .file_name()
                    .into_string()
                    .map_err(|name| anyhow::anyhow!("case {name:?} is not UTF-8"))?,
            );
        }
    }
    ensure!(!cases.is_empty(), "no fixture cases were found");
    let listed: BTreeSet<String> = expected.keys().cloned().collect();
    assert_eq!(
        cases, listed,
        "the fixture cases and expected.json's cases differ"
    );

    let mut wrong = Vec::new();
    for case in &cases {
        let report = check(&case_files(case)?);
        let want = &expected[case];
        let got = found(&report);
        if &got != want || !report.parse_errors.is_empty() {
            wrong.push(format!(
                "{case}:\n  expected {want:?}\n  got      {got:?}\n  parse errors {:?}",
                report
                    .parse_errors
                    .iter()
                    .map(|error| (&error.file, &error.message))
                    .collect::<Vec<_>>()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases differ from expected.json:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
    Ok(())
}

/// The message template of `rule` in `rules.md`'s table: the code span in
/// its row that starts with the rule id.
fn template(rule: &str) -> Result<String> {
    let rules = fs::read_to_string(rule_set().join("rules.md"))?;
    let row = rules
        .lines()
        .find(|line| line.starts_with(&format!("| {rule} |")))
        .with_context(|| format!("rules.md has no row for {rule}"))?;
    let start = row
        .find(&format!("`{rule} <file>"))
        .with_context(|| format!("{rule}'s row has no message"))?;
    let end = row
        .rfind('`')
        .filter(|end| *end > start)
        .with_context(|| format!("{rule}'s message is not closed"))?;
    Ok(row[start + 1..end].to_owned())
}

/// Brief, Tests: "Message format". Each finding of every bad case renders its
/// rule's template from `rules.md`, with `<file>`, `<job>` and `<n>` filled
/// in. CG1's `<cache>` is the step's own `cache` input where it has one
/// (`npm`, `pnpm`): the fix keeps the step's cache, gated. Where the step has
/// no `cache` input (`actions/cache`, setup-go's default), `rules.md` leaves
/// the slot's value open, so only the rest of the message is pinned.
#[test]
fn each_finding_renders_its_rules_message() -> Result<()> {
    let own_cache: BTreeMap<&str, &str> = [
        ("bad-ungated-cache", "npm"),
        ("bad-composite-action", "npm"),
        ("bad-yaml-extension", "pnpm"),
    ]
    .into_iter()
    .collect();
    let mut checked = 0;
    let mut wrong = Vec::new();
    for case in expected()?.keys().filter(|case| case.starts_with("bad-")) {
        for finding in check(&case_files(case)?).findings {
            let rule = finding.rule.to_string();
            let rendered = template(&rule)?
                .replace("<file>", &finding.file)
                .replace("<job>", &finding.job)
                .replace("<n>", &finding.step.to_string());
            checked += 1;
            let matches = match (rendered.split_once("<cache>"), own_cache.get(case.as_str())) {
                (None, _) => finding.message == rendered,
                (Some(_), Some(cache)) => finding.message == rendered.replace("<cache>", cache),
                (Some((before, after)), None) => {
                    finding.message.starts_with(before)
                        && finding.message.ends_with(after)
                        && finding.message.len() >= before.len() + after.len()
                }
            };
            if !matches {
                wrong.push(format!(
                    "{case} {rule}:\n  template {rendered}\n  message  {}",
                    finding.message
                ));
            }
        }
    }
    ensure!(checked >= 11, "only {checked} findings were rendered");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Brief, Tests: "Pin". `FIXTURES.sha256` is the SHA-256 of
/// `find fixtures expected.json rules.md -type f | LC_ALL=C sort | xargs sha256sum`
/// run in the rule set's folder (`FIXTURES.md`); a vendored copy that
/// drifted from the pinned set fails.
#[test]
fn the_vendored_rule_set_matches_its_pin() -> Result<()> {
    let root = rule_set();
    let mut paths: Vec<String> = files_under(&root.join("fixtures"))?
        .iter()
        .map(|path| Ok(format!("fixtures/{}", slash_path(path)?)))
        .collect::<Result<_>>()?;
    paths.push("expected.json".to_owned());
    paths.push("rules.md".to_owned());
    // `LC_ALL=C sort`: byte order.
    paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let mut listing = String::new();
    for path in &paths {
        let digest = Sha256::digest(fs::read(root.join(path))?);
        writeln!(listing, "{}  {path}", hex(&digest))?;
    }
    let computed = hex(&Sha256::digest(listing.as_bytes()));
    let pinned = fs::read_to_string(root.join("FIXTURES.sha256"))?;
    assert_eq!(
        computed,
        pinned.trim(),
        "the vendored cache-gate rule set drifted from FIXTURES.sha256; re-vendor it from playbook's workflow/cache-gate/:\n{listing}"
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Brief, Required 1 and Tests: "Parse error". An unparsable file is a
/// parse-error result of its own (not a panic, not silence), and the other
/// files are still checked.
#[test]
fn an_unparsable_file_is_a_parse_error_and_the_other_files_are_still_checked() -> Result<()> {
    let mut files = case_files("bad-ungated-cache")?;
    files.push((
        ".github/workflows/broken.yml".to_owned(),
        b"on: push\njobs:\n  build:\n    steps: [\n      - uses: actions/setup-node@v4\n".to_vec(),
    ));
    files.push((
        ".github/actions/setup/action.yml".to_owned(),
        vec![0xff, 0xfe, b':', b' ', 0x80, b'\n'],
    ));
    let report = check(&files);

    assert_eq!(
        found(&report),
        [Expected {
            file: ".github/workflows/ci.yml".to_owned(),
            job: "build".to_owned(),
            step: 1,
            rule: "CG1".to_owned(),
        }],
        "the parsable file's finding is still reported"
    );
    let mut errors: Vec<&str> = report
        .parse_errors
        .iter()
        .map(|error| error.file.as_str())
        .collect();
    errors.sort_unstable();
    assert_eq!(
        errors,
        [
            ".github/actions/setup/action.yml",
            ".github/workflows/broken.yml"
        ],
        "each unparsable file gives one parse error"
    );
    for error in &report.parse_errors {
        assert!(
            !error.message.trim().is_empty(),
            "{}: the parse error says why",
            error.file
        );
    }
    Ok(())
}

/// A workflow padded with a trailing comment to exactly `length` bytes.
fn padded_to(workflow: &[u8], length: usize) -> Vec<u8> {
    let mut bytes = workflow.to_vec();
    bytes.extend_from_slice(b"\n#");
    bytes.resize(length, b'x');
    bytes
}

/// The checker's untrusted-input guard on size (`MAX_FILE_BYTES`): a workflow
/// one byte over it is one parse error for that file and is not read, while
/// the same workflow at the limit is read, and a sibling file is checked
/// either way. The padded workflow has a CG1 finding, so a checker that read
/// it anyway would report one.
#[test]
fn a_file_over_the_size_limit_is_a_parse_error_and_the_other_files_are_still_checked() -> Result<()>
{
    let sibling = case_files("bad-ungated-cache")?;
    let workflow = sibling[0].1.clone();
    let with_big = |length: usize| {
        let mut files = sibling.clone();
        files.push((
            ".github/workflows/big.yml".to_owned(),
            padded_to(&workflow, length),
        ));
        check(&files)
    };
    let findings_of = |report: &Report, file: &str| {
        report
            .findings
            .iter()
            .filter(|finding| finding.file == file)
            .count()
    };

    let at_limit = with_big(MAX_FILE_BYTES);
    assert!(
        at_limit.parse_errors.is_empty(),
        "a file at the limit is read: {:?}",
        at_limit.parse_errors
    );
    assert_eq!(findings_of(&at_limit, ".github/workflows/big.yml"), 1);

    let over = with_big(MAX_FILE_BYTES + 1);
    assert_eq!(
        findings_of(&over, ".github/workflows/big.yml"),
        0,
        "a file over the limit is not read"
    );
    assert_eq!(
        findings_of(&over, ".github/workflows/ci.yml"),
        1,
        "the sibling file is still checked"
    );
    assert_eq!(over.parse_errors.len(), 1, "{:?}", over.parse_errors);
    assert_eq!(over.parse_errors[0].file, ".github/workflows/big.yml");
    assert!(
        !over.parse_errors[0].message.trim().is_empty(),
        "the parse error says why"
    );
    Ok(())
}

/// The checker's untrusted-input guard on alias expansion ("billion laughs"):
/// a small file whose nested aliases expand to far more than the limit's
/// nodes is one parse error for that file and is not expanded, while a
/// legitimate workflow that shares a mapping through an anchor and an alias
/// is still read through the alias. The bomb has a CG1 finding too, so a
/// checker that expanded it would report one.
#[test]
fn an_alias_bomb_is_a_parse_error_and_a_legitimate_alias_is_still_checked() -> Result<()> {
    let steps = "    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@v4\n        with:\n          node-version: 22\n          cache: npm\n";
    // Each level holds nine aliases of the one before: 9^5 times nine
    // scalars, past the limit from a file of a few hundred bytes.
    let mut bomb = String::from("x-bomb:\n  a: &a [x, x, x, x, x, x, x, x, x]\n");
    let mut previous = 'a';
    for level in ['b', 'c', 'd', 'e'] {
        let aliases = vec![format!("*{previous}"); 9].join(", ");
        writeln!(bomb, "  {level}: &{level} [{aliases}]")?;
        previous = level;
    }
    let aliases = vec![format!("*{previous}"); 9].join(", ");
    writeln!(bomb, "  f: [{aliases}]")?;
    assert!(
        bomb.len() < 2_000,
        "the bomb is small: {} bytes",
        bomb.len()
    );
    let bomb = format!("on: push\n{bomb}jobs:\n  build:\n{steps}");
    let shared = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@v4\n        with: &node\n          node-version: 22\n          cache: npm\n      - uses: actions/setup-node@v4\n        with: *node\n";
    let report = check(&[
        (".github/workflows/bomb.yml".to_owned(), bomb.into_bytes()),
        (
            ".github/workflows/shared.yml".to_owned(),
            shared.as_bytes().to_vec(),
        ),
    ]);

    assert_eq!(
        found(&report),
        [
            Expected {
                file: ".github/workflows/shared.yml".to_owned(),
                job: "build".to_owned(),
                step: 0,
                rule: "CG1".to_owned(),
            },
            Expected {
                file: ".github/workflows/shared.yml".to_owned(),
                job: "build".to_owned(),
                step: 1,
                rule: "CG1".to_owned(),
            },
        ],
        "the alias bomb gives no finding; the shared mapping is read through its alias"
    );
    assert_eq!(report.parse_errors.len(), 1, "{:?}", report.parse_errors);
    assert_eq!(report.parse_errors[0].file, ".github/workflows/bomb.yml");
    assert!(
        !report.parse_errors[0].message.trim().is_empty(),
        "the parse error says why"
    );
    Ok(())
}

/// `rules.md` CG3: the gate "in any input or its `if`" needs a detect step
/// earlier in the same job. The fixtures only reach it through an input, so
/// this pins the `if` path, and that a detect step before it clears it.
#[test]
fn a_gate_in_a_steps_if_needs_a_detect_step_before_it() -> Result<()> {
    let detect =
        "      - run: echo \"GRIDOPS_HOST_CACHE=${GRIDOPS_HOST_CACHE:-off}\" >> \"$GITHUB_ENV\"\n";
    let cache = "      - uses: actions/cache@v4\n        if: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}\n        with:\n          path: ~/.cargo\n          key: k\n";
    let workflow = |steps: &str| {
        vec![(
            ".github/workflows/ci.yml".to_owned(),
            format!("on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n{steps}")
                .into_bytes(),
        )]
    };

    let without = check(&workflow(cache));
    assert_eq!(
        found(&without),
        [Expected {
            file: ".github/workflows/ci.yml".to_owned(),
            job: "build".to_owned(),
            step: 0,
            rule: "CG3".to_owned(),
        }],
        "a gated `if` with no detect step before it is CG3 (and only CG3)"
    );

    let with = check(&workflow(&format!("{detect}{cache}")));
    assert_eq!(
        found(&with),
        [],
        "a detect step before it clears the finding"
    );
    Ok(())
}

// The concern mapping (brief, "Concern seam" (b) and (d)).

const REPOSITORY: &str = "acme/widgets";
const FIRST_SEEN: i64 = 1_800_000_000_000;

fn stored(rule: &str, job: Option<&str>, step: Option<i64>, message: &str) -> StoredFinding {
    StoredFinding {
        repository: REPOSITORY.to_owned(),
        file: ".github/workflows/ci.yml".to_owned(),
        job: job.map(ToOwned::to_owned),
        step,
        rule: rule.to_owned(),
        message: message.to_owned(),
        first_seen_at: FIRST_SEEN,
    }
}

fn only<'a>(concerns: &'a [Concern], key: &str) -> Result<&'a Concern> {
    let matching: Vec<&Concern> = concerns.iter().filter(|c| c.key == key).collect();
    match matching.as_slice() {
        [concern] => Ok(concern),
        _ => bail!(
            "expected one concern keyed {key}, got {}: {concerns:#?}",
            matching.len()
        ),
    }
}

/// (d): a finding is a warning keyed
/// `cache-gate:<owner>/<repo>:<file>:<job>:<step>:<rule>`, about the fleet,
/// with no link; its title names the repository and the rule, its detail is
/// the stored message (A's warning 1), and `since` is its first sighting
/// (A's warning 2).
#[test]
fn a_stored_finding_is_a_warning_keyed_by_repository_file_job_step_and_rule() -> Result<()> {
    let message = "CG1 .github/workflows/ci.yml job build step 1: a GitHub Actions cache that is not off on GridOps hosts with the host package cache. Add the detect step before it and gate the cache: cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' && 'npm' || '' }} (for actions/cache: if: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}).";
    let mapped = concerns(
        &[
            stored("CG1", Some("build"), Some(1), message),
            stored("CG2", Some("build"), Some(1), "the CG2 message"),
        ],
        &[],
    );
    assert_eq!(mapped.len(), 2, "one concern per finding: {mapped:#?}");
    let concern = only(
        &mapped,
        "cache-gate:acme/widgets:.github/workflows/ci.yml:build:1:CG1",
    )?;
    assert_eq!(concern.severity, Severity::Warning);
    assert_eq!(concern.subject, ConcernSubject::Fleet);
    assert_eq!(concern.link, None);
    assert_eq!(concern.since, Some(FIRST_SEEN));
    assert_eq!(concern.detail, message);
    assert!(
        concern.title.contains(REPOSITORY) && concern.title.contains("CG1"),
        "the title names the repository and the rule: {:?}",
        concern.title
    );
    let other = only(
        &mapped,
        "cache-gate:acme/widgets:.github/workflows/ci.yml:build:1:CG2",
    )?;
    assert_eq!(other.detail, "the CG2 message");
    Ok(())
}

/// Brief, Required 3 and (d): a repository that could not be scanned is one
/// info concern keyed `cache-gate-unscanned:<owner>/<repo>`, about the fleet,
/// with no link; the title names the repository, the detail gives the
/// reason, and `since` is when it first could not be scanned.
#[test]
fn a_repository_that_could_not_be_scanned_is_one_info_concern() -> Result<()> {
    let mapped = concerns(
        &[],
        &[Unscanned {
            repository: REPOSITORY.to_owned(),
            reason: "GitHub answered 404 Not Found".to_owned(),
            since: FIRST_SEEN,
        }],
    );
    assert_eq!(mapped.len(), 1, "{mapped:#?}");
    let concern = only(&mapped, "cache-gate-unscanned:acme/widgets")?;
    assert_eq!(concern.severity, Severity::Info);
    assert_eq!(concern.subject, ConcernSubject::Fleet);
    assert_eq!(concern.link, None);
    assert_eq!(concern.since, Some(FIRST_SEEN));
    assert!(concern.title.contains(REPOSITORY), "{:?}", concern.title);
    assert!(
        concern.detail.contains("GitHub answered 404 Not Found"),
        "the detail gives the reason: {:?}",
        concern.detail
    );
    Ok(())
}

/// A's warning 3 (adopted): an unparsable file is stored as a finding row
/// with rule `parse-error` and no job or step, and is a warning of its own
/// keyed `cache-gate-parse-error:<owner>/<repo>:<file>`, whose detail is the
/// parser's message.
#[test]
fn a_parse_error_row_is_a_concern_of_its_own() -> Result<()> {
    let mapped = concerns(
        &[stored(
            "parse-error",
            None,
            None,
            "did not find expected node content at line 5 column 1",
        )],
        &[],
    );
    assert_eq!(mapped.len(), 1, "{mapped:#?}");
    let concern = only(
        &mapped,
        "cache-gate-parse-error:acme/widgets:.github/workflows/ci.yml",
    )?;
    assert_eq!(concern.severity, Severity::Warning);
    assert_eq!(concern.subject, ConcernSubject::Fleet);
    assert_eq!(concern.link, None);
    assert_eq!(concern.since, Some(FIRST_SEEN));
    assert!(concern.title.contains(REPOSITORY), "{:?}", concern.title);
    assert!(
        concern
            .detail
            .contains("did not find expected node content at line 5 column 1"),
        "{:?}",
        concern.detail
    );
    Ok(())
}

/// Brief, Required 5 and (d): the gate, the rules and the scan are
/// documented in `docs/fleet-agent.md`'s existing "Skipping a workflow's own
/// dependency cache" section, and the new concerns are rows of
/// `docs/design/fleet-health.md`'s Live table.
#[test]
fn the_cache_gate_and_its_concerns_are_documented() -> Result<()> {
    let agent = include_str!("../../../docs/fleet-agent.md");
    let start = agent
        .find("### Skipping a workflow's own dependency cache")
        .context(
            "docs/fleet-agent.md lost its \"Skipping a workflow's own dependency cache\" section",
        )?;
    let rest = &agent[start..];
    let section = &rest[..rest[4..].find("\n## ").map_or(rest.len(), |end| end + 4)];
    for needed in [
        "CG1",
        "CG2",
        "CG3",
        "package-manager-cache",
        "workflow/cache-gate/rules.md",
        "Contents",
    ] {
        assert!(
            section.contains(needed),
            "the section does not mention {needed:?}"
        );
    }

    let health = include_str!("../../../docs/design/fleet-health.md");
    let live = &health[health
        .find("**Live** (`collect_live`")
        .context("docs/design/fleet-health.md lost its Live concerns table")?..];
    let table: Vec<&str> = live
        .lines()
        .skip(1)
        .skip_while(|line| !line.starts_with('|'))
        .take_while(|line| line.starts_with('|'))
        .collect();
    for key in [
        "| `cache-gate:<owner>/<repo>:<file>:<job>:<step>:<rule>` |",
        "| `cache-gate-unscanned:<owner>/<repo>` |",
        "| `cache-gate-parse-error:<owner>/<repo>:<file>` |",
    ] {
        assert!(
            table.iter().any(|row| row.starts_with(key)),
            "the Live table has no row starting {key}"
        );
    }
    Ok(())
}
