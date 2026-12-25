// #467: a push to master does not repeat the tests when its pull request passed on the same files.
//
//   node scripts/reuse-pr-run.mjs    (env: GITHUB_EVENT_NAME, GITHUB_EVENT_PATH, GITHUB_REF, GITHUB_REPOSITORY, GITHUB_SHA, GITHUB_TOKEN, GITHUB_API_URL, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY)
//
// A pull request's run tests the merge of its branch with master as master was then. GitHub does not say later which merge that was, so this asks for
// a case where there is only one answer: the branch already held all of master when it was merged. Then every such merge is the branch itself,
// also for an earlier run of the same commit, because master only grows. If the merge on master has the branch's tree too, the run tested these very files.
// Two settings of the repository carry this: force pushes to master stay blocked, and ci.yml runs on pull requests into master only.
//
// It fails safe: only the whole chain of evidence skips. Any other push, any doubt and any error answers skip=false, and everything runs.
// The workflow and this script are always tested on master: a pull request runs its own copy of them.
// To test a skipped commit all the same, start the CI workflow by hand: a re-run of the push decides the same again. Node builtins only.
import { appendFileSync, readFileSync, realpathSync } from "node:fs";
import process from "node:process";
import { fileURLToPath } from "node:url";

const WORKFLOW = ".github/workflows/ci.yml";
/** A push that changes one of these is always tested. */
const ALWAYS_TESTED = [/^\.github\//, /^scripts\/reuse-pr-run\.mjs$/];
/** The jobs that must have passed. Each test part passes or fails on its own, so at least one is asked for by name and every one must be green. */
const REQUIRED = ["Web build, lint, and tests", "Rust format and lint", "Rust format, lint, and tests"];
const PART = /^Rust tests \(part \d+ of (\d+)\)$/;
/** GitHub names at most this many files in a comparison. */
const MAX_FILES = 300;

const no = (reason) => ({ skip: false, reason });

/** What is wrong with the jobs of a passed run, or null when every test job ran and passed. */
function jobsProblem(answer) {
  const jobs = answer?.jobs;
  if (!Array.isArray(jobs) || jobs.length !== answer.total_count) return "its list of jobs is not whole";
  const bad = jobs.find((job) => job.status !== "completed" || !["success", "skipped"].includes(job.conclusion));
  if (bad) return `its job "${bad.name}" did not pass`;
  const passed = jobs.filter((job) => job.conclusion === "success").map((job) => job.name);
  const missing = REQUIRED.find((name) => !passed.includes(name));
  if (missing) return `its job "${missing}" did not run`;
  const elsewhere = jobs.find((job) => job.conclusion === "success" && (REQUIRED.includes(job.name) || PART.test(job.name)) && !job.labels?.some((label) => label.startsWith("self-hosted")));
  if (elsewhere) return `its job "${elsewhere.name}" did not run on the runners that master uses`;
  const parts = passed.filter((name) => PART.test(name));
  const count = Number(PART.exec(parts[0] ?? "")?.[1]);
  if (!(count > 0) || new Set(parts).size !== count) return "not every part of the Rust tests ran";
  return null;
}

/** The last commit of the pull request that was squashed into `sha`, or null. It only says where to look: every proof below is about that commit itself. */
async function squashedHead({ api, repo, sha }) {
  const pulls = await api(`/repos/${repo}/commits/${sha}/pulls`);
  return pulls.find((pull) => pull.merge_commit_sha === sha && pull.merged_at && pull.base?.ref === "master")?.head?.sha ?? null;
}

/**
 * Whether this push may skip its tests, and why.
 * @param {{ event: string, ref: string, repo: string, sha: string, push: { before?: string, forced?: boolean }, api: (path: string) => Promise<any> }} input
 */
export async function decide({ event, ref, repo, sha, push, api }) {
  if (event !== "push" || ref !== "refs/heads/master") return no("this is not a push to master");
  try {
    const merge = await api(`/repos/${repo}/git/commits/${sha}`);
    if (merge?.sha !== sha || ![1, 2].includes(merge.parents?.length)) return no("this commit is not the merge of one branch");
    const before = merge.parents[0].sha;
    if (push?.forced !== false || push.before !== before) return no("the push did more than add this one commit to master");
    const head = merge.parents[1]?.sha ?? (await squashedHead({ api, repo, sha }));
    if (head === null) return no("this commit came from no merged pull request");
    const branch = await api(`/repos/${repo}/git/commits/${head}`);
    if (typeof merge.tree?.sha !== "string" || branch?.tree?.sha !== merge.tree.sha) return no("master holds other files than the branch did");
    const compared = await api(`/repos/${repo}/compare/${before}...${head}`);
    if (compared?.merge_base_commit?.sha !== before) return no("the branch did not hold all of master, so its run tested another merge");
    if (!Array.isArray(compared.files) || compared.files.length >= MAX_FILES) return no("the list of changed files is not whole");
    const changed = compared.files.flatMap((file) => [file.filename, file.previous_filename]).find((name) => name !== undefined && ALWAYS_TESTED.some((rule) => rule.test(name)));
    if (changed) return no(`it changes ${changed}, which is always tested on master`);
    const { workflow_runs: runs } = await api(`/repos/${repo}/actions/workflows/ci.yml/runs?event=pull_request&head_sha=${head}&per_page=100`);
    // A run made after the merge tested the branch with a later master. A re-run keeps the time and the commit of its first try.
    const merged = Date.parse(merge.committer?.date);
    const passed = runs.filter((run) => Date.parse(run.created_at) < merged && run.event === "pull_request" && run.head_sha === head && run.path === WORKFLOW && run.head_repository?.full_name === repo && run.status === "completed" && run.conclusion === "success");
    if (passed.length === 0) return no("no finished, green run of its pull request from before the merge was found");
    let problem = "";
    for (const run of passed) {
      problem = jobsProblem(await api(`/repos/${repo}/actions/runs/${run.id}/jobs?filter=latest&per_page=100`));
      if (problem === null) return { skip: true, reason: `the pull request's run tested the same files and passed: ${run.html_url}` };
    }
    return no(`the pull request's run does not count: ${problem}`);
  } catch (error) {
    return no(`the answer could not be found: ${error.message}`);
  }
}

/** One GET from GitHub's API, tried three times. */
async function get(path) {
  let last;
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    try {
      const response = await fetch(`${process.env.GITHUB_API_URL ?? "https://api.github.com"}${path}`, {
        headers: { accept: "application/vnd.github+json", authorization: `Bearer ${process.env.GITHUB_TOKEN}`, "user-agent": "gridops-ci" },
        signal: AbortSignal.timeout(15_000),
      });
      if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
      return await response.json();
    } catch (error) {
      last = error;
      if (attempt < 3) await new Promise((resolve) => setTimeout(resolve, attempt * 2_000));
    }
  }
  throw last;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const env = process.env;
  const { skip, reason } = await decide({ event: env.GITHUB_EVENT_NAME, ref: env.GITHUB_REF, repo: env.GITHUB_REPOSITORY, sha: env.GITHUB_SHA, push: JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, "utf8")), api: get });
  const text = skip ? `The tests are not repeated: ${reason}` : `Everything runs: ${reason}`;
  console.log(text);
  if (env.GITHUB_STEP_SUMMARY) appendFileSync(env.GITHUB_STEP_SUMMARY, `${text}\n`);
  if (env.GITHUB_OUTPUT) appendFileSync(env.GITHUB_OUTPUT, `skip=${skip}\n`);
}
