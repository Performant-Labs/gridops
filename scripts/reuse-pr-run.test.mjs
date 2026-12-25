import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { decide } from "./reuse-pr-run.mjs";

const REPO = "o/r";
const [MASTER, HEAD, MERGE] = ["a", "b", "c"].map((c) => c.repeat(40));
const job = (name, conclusion = "success") => ({ name, status: "completed", conclusion, labels: ["self-hosted-linux"] });
const JOBS = [
  job("Web build, lint, and tests"), job("Fleet health guard"), job("Rust format and lint"),
  ...[1, 2, 3, 4, 5].map((n) => job(`Rust tests (part ${n} of 5)`)), job("Rust format, lint, and tests"),
];

/** GitHub's answers for a pull request that was up to date with master when it was merged and passed. */
function world(change = () => {}) {
  const run = { id: 7, event: "pull_request", status: "completed", conclusion: "success", created_at: "2026-12-24T10:00:00Z", head_sha: HEAD, path: ".github/workflows/ci.yml", head_repository: { full_name: REPO }, html_url: "https://example.test/run/7" };
  const w = {
    [`/repos/${REPO}/git/commits/${MERGE}`]: { sha: MERGE, committer: { date: "2026-12-24T11:00:00Z" }, tree: { sha: "tree" }, parents: [{ sha: MASTER }, { sha: HEAD }] },
    [`/repos/${REPO}/git/commits/${HEAD}`]: { sha: HEAD, tree: { sha: "tree" }, parents: [{ sha: MASTER }] },
    [`/repos/${REPO}/compare/${MASTER}...${HEAD}`]: { merge_base_commit: { sha: MASTER }, files: [{ filename: "crates/x.rs" }] },
    [`/repos/${REPO}/actions/workflows/ci.yml/runs?event=pull_request&head_sha=${HEAD}&per_page=100`]: { total_count: 1, workflow_runs: [run] },
    [`/repos/${REPO}/actions/runs/7/jobs?filter=latest&per_page=100`]: { total_count: JOBS.length + 1, jobs: [...structuredClone(JOBS), job("Reuse the pull request's run", "skipped")] },
  };
  change(w, run);
  return w;
}
const ask = (w, input = {}) => decide({
  event: "push", ref: "refs/heads/master", repo: REPO, sha: MERGE, push: { before: MASTER, forced: false }, ...input,
  api: async (path) => { if (!(path in w)) throw new Error(`no answer for ${path}`); return w[path]; },
});
const COMPARE = `/repos/${REPO}/compare/${MASTER}...${HEAD}`;
const RUNS = `/repos/${REPO}/actions/workflows/ci.yml/runs?event=pull_request&head_sha=${HEAD}&per_page=100`;
const RUN_JOBS = `/repos/${REPO}/actions/runs/7/jobs?filter=latest&per_page=100`;

test("a merge whose pull request was up to date with master and passed is not tested again, and the run is named", async () => {
  const answer = await ask(world());
  assert.equal(answer.skip, true, answer.reason);
  assert.match(answer.reason, /https:\/\/example\.test\/run\/7/);
});

const PULLS = `/repos/${REPO}/commits/${MERGE}/pulls`;
const squash = (w) => {
  w[`/repos/${REPO}/git/commits/${MERGE}`].parents.pop();
  w[PULLS] = [{ merge_commit_sha: MERGE, merged_at: "2026-12-24T00:00:00Z", base: { ref: "master" }, head: { sha: HEAD } }];
};
test("a squashed pull request that was up to date and passed is not tested again either", async () => {
  const answer = await ask(world(squash));
  assert.equal(answer.skip, true, answer.reason);
});

const doubts = {
  "a dispatched run": [undefined, { event: "workflow_dispatch" }],
  "another branch": [undefined, { ref: "refs/heads/other" }],
  "a direct push": [(w) => { w[`/repos/${REPO}/git/commits/${MERGE}`].parents.pop(); w[PULLS] = []; }],
  "a commit of a pull request that was not merged as this commit": [(w) => { squash(w); w[PULLS][0].merge_commit_sha = HEAD; }],
  "a squash into another branch": [(w) => { squash(w); w[PULLS][0].base.ref = "other"; }],
  "a squash of a branch behind master": [(w) => { squash(w); w[COMPARE].merge_base_commit.sha = "e".repeat(40); }],
  "a force push": [undefined, { push: { before: MASTER, forced: true } }],
  "a push of more than this one commit": [undefined, { push: { before: "f".repeat(40), forced: false } }],
  "a push that says nothing about itself": [undefined, { push: {} }],
  "a run from after the merge, of another pull request with the same commit": [(_, run) => { run.created_at = "2026-12-24T12:00:00Z"; }],
  "a run without a time": [(_, run) => { delete run.created_at; }],
  "a merge without a time": [(w) => { delete w[`/repos/${REPO}/git/commits/${MERGE}`].committer; }],
  "a run on GitHub's own runners": [(w) => { w[RUN_JOBS].jobs.find((j) => j.name === "Rust tests (part 2 of 5)").labels = ["ubuntu-latest"]; }],
  "a merge of three": [(w) => { w[`/repos/${REPO}/git/commits/${MERGE}`].parents.push({ sha: "d".repeat(40) }); }],
  "another tree": [(w) => { w[`/repos/${REPO}/git/commits/${HEAD}`].tree.sha = "other"; }],
  "a tree that is missing on both sides": [(w) => { delete w[`/repos/${REPO}/git/commits/${HEAD}`].tree.sha; delete w[`/repos/${REPO}/git/commits/${MERGE}`].tree.sha; }],
  "a branch behind master, whose run tested another merge": [(w) => { w[COMPARE].merge_base_commit.sha = "e".repeat(40); }],
  "a change of the workflow": [(w) => { w[COMPARE].files.push({ filename: ".github/workflows/ci.yml" }); }],
  "a file moved out of .github": [(w) => { w[COMPARE].files.push({ filename: "x.yml", previous_filename: ".github/workflows/ci.yml" }); }],
  "a change of this decision": [(w) => { w[COMPARE].files.push({ filename: "scripts/reuse-pr-run.mjs" }); }],
  "a run with one Rust part missing": [(w) => { w[RUN_JOBS].jobs = w[RUN_JOBS].jobs.filter((j) => !j.name.includes("(part 5")); w[RUN_JOBS].total_count -= 1; }],
  "a list of files that GitHub cut short": [(w) => { w[COMPARE].files = Array.from({ length: 300 }, (_, i) => ({ filename: `f${i}` })); }],
  "no list of files": [(w) => { delete w[COMPARE].files; }],
  "no run": [(w) => { w[RUNS].workflow_runs = []; }],
  "a failed run": [(_, run) => { run.conclusion = "failure"; }],
  "a run still going": [(_, run) => { run.status = "in_progress"; run.conclusion = null; }],
  "a run of another commit": [(_, run) => { run.head_sha = MASTER; }],
  "a run of another event": [(_, run) => { run.event = "push"; }],
  "a run of another workflow": [(_, run) => { run.path = ".github/workflows/other.yml"; }],
  "a run from a fork": [(_, run) => { run.head_repository.full_name = "fork/r"; }],
  "a passed run whose Rust jobs were skipped": [(w) => { w[RUN_JOBS].jobs.find((j) => j.name === "Rust tests (part 3 of 5)").conclusion = "skipped"; }],
  "a run without the web job": [(w) => { w[RUN_JOBS].jobs = w[RUN_JOBS].jobs.filter((j) => !j.name.startsWith("Web")); w[RUN_JOBS].total_count -= 1; }],
  "a run without any Rust part": [(w) => { w[RUN_JOBS].jobs = w[RUN_JOBS].jobs.filter((j) => !j.name.includes("(part")); w[RUN_JOBS].total_count -= 5; }],
  "a job that failed in a passed run": [(w) => { w[RUN_JOBS].jobs.push(job("New job", "failure")); w[RUN_JOBS].total_count += 1; }],
  "a list of jobs that is not whole": [(w) => { w[RUN_JOBS].total_count += 1; }],
  "GitHub not answering": [(w) => { delete w[RUNS]; }],
};
for (const [name, [change, input]] of Object.entries(doubts)) {
  test(`everything runs on ${name}`, async () => {
    const answer = await ask(world(change), input);
    assert.equal(answer.skip, false);
    assert.ok(answer.reason.length > 0);
  });
}

test("an older failed run beside the passed one does not matter: both tested the same tree", async () => {
  const w = world((w, run) => { w[RUNS].workflow_runs.unshift({ ...run, id: 8, conclusion: "cancelled" }); });
  assert.equal((await ask(w)).skip, true);
});

test("the workflow: only a push asks, only skip=true skips, and a failed decision runs everything", () => {
  const workflow = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../.github/workflows/ci.yml"), "utf8");
  const block = (id) => workflow.match(new RegExp(`^  ${id}:\\n(?:(?:    .*| *#.*)?\\n)*`, "m"))?.[0] ?? "";
  assert.match(block("reuse"), /^    if: github\.event_name == 'push'$/m);
  assert.match(block("reuse"), /^      skip: \$\{\{ steps\.decide\.outputs\.skip \}\}$/m);
  for (const id of ["web", "rust-checks", "rust-tests"]) {
    assert.match(block(id), /^    needs: reuse$/m, id);
    assert.match(block(id), /^    if: \$\{\{ !cancelled\(\) && needs\.reuse\.outputs\.skip != 'true' \}\}$/m, id);
  }
  assert.match(block("rust"), /^    needs: \[reuse, rust-checks, rust-tests\]$/m);
  assert.match(block("rust"), /^    if: \$\{\{ always\(\) && needs\.reuse\.outputs\.skip != 'true' \}\}$/m);
  // The names the decision asks for are the names of the jobs.
  for (const name of ["Web build, lint, and tests", "Rust format and lint", "Rust format, lint, and tests", "Rust tests (part ${{ matrix.part }} of 5)"]) assert.ok(workflow.includes(`    name: ${name}\n`), name);
});
