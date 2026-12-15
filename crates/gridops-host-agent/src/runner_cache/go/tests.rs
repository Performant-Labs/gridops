//! The Go prefetch's decisions (#378): the specs a job's files name, the request record, the
//! release list and which releases a round fetches. The download, extraction and harvest are in
//! `tests/go_prefetch.rs`.

use std::fs;

use anyhow::Result;

use super::*;

fn spec(text: &str) -> Result<GoSpec> {
    GoSpec::parse(text).with_context(|| format!("{text} is a spec"))
}

fn version(text: &str) -> Result<GoVersion> {
    GoVersion::parse(text).with_context(|| format!("{text} is a version"))
}

#[test]
fn a_spec_is_a_plain_version_or_a_minor_line() -> Result<()> {
    assert_eq!(spec("1.27.1")?.to_string(), "1.27.1");
    assert_eq!(spec("go1.27.1")?.to_string(), "1.27.1");
    assert_eq!(spec("v1.27")?.to_string(), "1.27");
    assert_eq!(spec("1.27.x")?.to_string(), "1.27");
    for no_spec in [
        "",
        "stable",
        "oldstable",
        "1",
        ">=1.25",
        "^1.25",
        "1.27rc1",
        "1.27.1.2",
        "1.27.-1",
        "${{ matrix.go }}",
        "0.9",
        "1.27.99999",
        "1.27 1",
    ] {
        assert_eq!(GoSpec::parse(no_spec), None, "{no_spec:?} is no spec");
    }
    Ok(())
}

#[test]
fn a_version_names_go_first_releases_as_setup_go_does() -> Result<()> {
    assert_eq!(version("go1.20")?.to_string(), "1.20.0");
    assert_eq!(version("go1.27.1")?.to_string(), "1.27.1");
    assert_eq!(version("1.24.11")?.to_string(), "1.24.11");
    assert_eq!(GoVersion::parse("1.27.x"), None);
    assert_eq!(GoVersion::parse("go1.27rc1"), None);
    Ok(())
}

#[test]
fn an_exact_spec_needs_its_version_and_a_line_any_patch_of_it() -> Result<()> {
    let held = [version("1.27.1")?, version("1.24.11")?];
    assert!(unsatisfied(&[spec("1.27.1")?, spec("1.27")?, spec("1.24")?], &held).is_empty());
    assert_eq!(
        unsatisfied(&[spec("1.27.2")?, spec("1.25")?, spec("1.24.11")?], &held),
        vec![spec("1.27.2")?, spec("1.25")?]
    );
    Ok(())
}

#[test]
fn go_mod_names_its_go_and_toolchain_lines() -> Result<()> {
    let text = "module example.com/m\n\ngo 1.27 // the language version\n\ntoolchain go1.27.1\n\nrequire (\n\tgo.example.com/x v1.2.3\n)\n";
    assert_eq!(specs_in_go_mod(text), vec![spec("1.27")?, spec("1.27.1")?]);
    assert_eq!(specs_in_go_mod("toolchain default\n"), vec![]);
    Ok(())
}

#[test]
fn a_workflow_names_its_literal_go_versions() -> Result<()> {
    let text = r#"
jobs:
  a:
    steps:
      - uses: actions/setup-go@v6
        with:
          go-version: '1.27.1' # pinned
      - uses: actions/setup-go@v6
        with:
          go-version: "1.25.x"
      - uses: actions/setup-go@v6
        with:
          go-version: 1.24
      - uses: actions/setup-go@v6
        with:
          go-version: ${{ matrix.go }}
          go-version-file: go.mod
      - uses: actions/setup-go@v6
        with:
          go-version: [ '1.22.3', 1.23 ]
      - uses: actions/setup-go@v6
        with:
          go-version: stable
"#;
    assert_eq!(
        specs_in_workflow(text),
        vec![
            spec("1.27.1")?,
            spec("1.25")?,
            spec("1.24")?,
            spec("1.22.3")?,
            spec("1.23")?
        ]
    );
    Ok(())
}

#[test]
fn the_checkouts_in_a_work_folder_are_read_but_not_the_runner_folders_or_links() -> Result<()> {
    let work = tempfile::tempdir()?;
    let checkout = work.path().join("repo").join("repo");
    fs::create_dir_all(checkout.join(".github").join("workflows"))?;
    fs::write(checkout.join("go.mod"), "module m\n\ngo 1.27\n")?;
    fs::write(
        checkout.join(".github").join("workflows").join("ci.yml"),
        "      go-version: '1.27.1'\n",
    )?;
    fs::write(
        checkout.join(".github").join("workflows").join("notes.txt"),
        "go-version: 1.20.1\n",
    )?;
    // The runner's own folders and a link to elsewhere are not checkouts.
    let tool = work.path().join("_tool").join("go");
    fs::create_dir_all(&tool)?;
    fs::write(tool.join("go.mod"), "go 1.19\n")?;
    let elsewhere = tempfile::tempdir()?;
    fs::create_dir_all(elsewhere.path().join("x"))?;
    fs::write(elsewhere.path().join("x").join("go.mod"), "go 1.18\n")?;
    std::os::unix::fs::symlink(elsewhere.path(), work.path().join("linked"))?;
    // A go.mod that is a link is not read.
    let other = work.path().join("other").join("other");
    fs::create_dir_all(&other)?;
    std::os::unix::fs::symlink(
        elsewhere.path().join("x").join("go.mod"),
        other.join("go.mod"),
    )?;

    assert_eq!(
        requested_specs(work.path()),
        vec![spec("1.27")?, spec("1.27.1")?]
    );
    assert_eq!(requested_specs(&work.path().join("missing")), vec![]);
    Ok(())
}

#[test]
fn a_request_is_kept_while_it_is_seen_and_dropped_after_it_is_not() -> Result<()> {
    let day = 24 * 60 * 60;
    let mut requests = Requests::default();
    requests.record(&[spec("1.27.1")?, spec("1.24")?], 1_000 * day);
    requests.record(&[spec("1.27.1")?], 1_020 * day);
    let parsed = Requests::parse(&requests.render());
    assert_eq!(parsed, requests);
    assert_eq!(
        parsed.recent(1_025 * day),
        vec![spec("1.24")?, spec("1.27.1")?]
    );
    assert_eq!(parsed.recent(1_031 * day), vec![spec("1.27.1")?]);
    assert_eq!(parsed.recent(1_051 * day), vec![]);
    // Recording drops what is past its time.
    requests.record(&[spec("1.25")?], 1_031 * day);
    assert_eq!(
        requests.recent(1_031 * day),
        vec![spec("1.25")?, spec("1.27.1")?]
    );
    assert_eq!(
        Requests::parse("1.27.1 12\nnot a line\n1.27rc1 3\n1.26 x\n").recent(12),
        vec![spec("1.27.1")?]
    );
    Ok(())
}

#[test]
fn at_most_the_last_seen_requests_are_kept() -> Result<()> {
    let mut requests = Requests::default();
    let specs: Vec<GoSpec> = (0..80)
        .map(|minor| spec(&format!("1.{minor}.1")))
        .collect::<Result<_>>()?;
    for (seen, spec) in specs.iter().enumerate() {
        requests.record(&[*spec], 1_000 + seen as u64);
    }
    let kept = requests.recent(2_000);
    assert_eq!(kept.len(), MAX_REQUESTS);
    assert!(!kept.contains(&specs[0]) && kept.contains(&specs[79]));
    Ok(())
}

const LIST: &str = r#"[
  {"version":"go1.27.5","stable":true,"files":[
    {"filename":"go1.27.5.linux-amd64.tar.gz","os":"linux","arch":"amd64","version":"go1.27.5","sha256":"174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91","size":70771336,"kind":"archive"},
    {"filename":"go1.27.5.src.tar.gz","os":"","arch":"","version":"go1.27.5","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":10,"kind":"source"}]},
  {"version":"go1.28rc1","stable":false,"files":[
    {"filename":"go1.28rc1.linux-amd64.tar.gz","os":"linux","arch":"amd64","version":"go1.28rc1","sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","size":10,"kind":"archive"}]},
  {"version":"go1.27.1","stable":true,"files":[
    {"filename":"go1.27.1.linux-amd64.tar.gz","os":"linux","arch":"amd64","version":"go1.27.1","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","size":70000000,"kind":"archive"},
    {"filename":"go1.27.1.linux-arm64.tar.gz","os":"linux","arch":"arm64","version":"go1.27.1","sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","size":66000000,"kind":"archive"}]},
  {"version":"go1.26.0","stable":true,"files":[
    {"filename":"../go1.26.0.linux-amd64.tar.gz","os":"linux","arch":"amd64","version":"go1.26.0","sha256":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","size":10,"kind":"archive"}]},
  {"version":"go1.20","stable":true,"files":[
    {"filename":"go1.20.linux-amd64.tar.gz","os":"linux","arch":"amd64","version":"go1.20","sha256":"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF","size":10,"kind":"archive"}]}
]"#;

#[test]
fn the_list_gives_each_stable_releases_archive_for_the_arch() -> Result<()> {
    let releases = parse_releases(LIST.as_bytes(), "amd64")?;
    let versions: Vec<String> = releases
        .iter()
        .map(|release| release.version.to_string())
        .collect();
    // The release candidate, the odd file name and the upper-case SHA-256 are left out.
    assert_eq!(versions, ["1.27.5", "1.27.1"]);
    assert_eq!(releases[1].filename, "go1.27.1.linux-amd64.tar.gz");
    assert_eq!(releases[1].size, 70_000_000);
    let arm: Vec<String> = parse_releases(LIST.as_bytes(), "arm64")?
        .iter()
        .map(|release| release.filename.clone())
        .collect();
    assert_eq!(arm, ["go1.27.1.linux-arm64.tar.gz"]);
    assert!(parse_releases(b"{}", "amd64").is_err());
    assert_eq!(go_arch("x64"), Some("amd64"));
    assert_eq!(go_arch("arm64"), Some("arm64"));
    assert_eq!(go_arch("ia32"), None);
    Ok(())
}

#[test]
fn a_round_fetches_an_exact_version_and_a_lines_newest_patch_once() -> Result<()> {
    let releases = parse_releases(LIST.as_bytes(), "amd64")?;
    let names = |chosen: Vec<&GoRelease>| -> Vec<String> {
        chosen
            .iter()
            .map(|release| release.version.to_string())
            .collect()
    };
    // The exact pin is fetched; the line it belongs to is then satisfied by it.
    assert_eq!(
        names(targets(&[spec("1.27")?, spec("1.27.1")?], &[], &releases)),
        ["1.27.1"]
    );
    // A line alone gets its newest patch.
    assert_eq!(names(targets(&[spec("1.27")?], &[], &releases)), ["1.27.5"]);
    // What the store holds is not fetched; a spec no stable release matches gets nothing.
    assert_eq!(
        names(targets(
            &[spec("1.27")?, spec("1.28")?, spec("1.27.9")?],
            &[version("1.27.1")?],
            &releases
        )),
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn only_the_exact_value_on_turns_the_prefetch_on() {
    assert!(prefetch_enabled(Some("on")));
    for off in [
        None,
        Some(""),
        Some("ON"),
        Some("On"),
        Some("1"),
        Some("true"),
        Some("yes"),
        Some(" on"),
    ] {
        assert!(!prefetch_enabled(off), "{off:?} leaves it off");
    }
}
