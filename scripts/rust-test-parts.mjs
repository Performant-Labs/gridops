// CI runs the Rust tests in parts, each in a job of its own. This file says which test program is in
// which part, runs one part, and finds a program that is in no part or in two.
//
//   node scripts/rust-test-parts.mjs check      exit 1 unless every test program is in exactly one part
//   node scripts/rust-test-parts.mjs run <part> run that part's tests with cargo
//
// A NEW TEST FILE (crates/<crate>/tests/<name>.rs) needs one line below: "test <name>", in the part that
// holds its crate's other files. New tests inside a program that is already listed need nothing.
//
// A program too slow for one part is cut into slices by the names of its tests (`slices` below). The last
// slice runs what no other slice names, so a new test is always in one. Before a slice runs, the script asks
// the built program for its tests and fails unless every one is in exactly one slice.
//
// The programs come from cargo itself (`cargo metadata`), so a new one cannot be missed. Node builtins only.
import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Program -> its slices. Slice "<program> 1" runs the tests whose name contains one of the first list's words, "<program> 2" those of the
 * second list that slice 1 does not run, and so on; "<program> rest" runs every test that contains none of the words.
 */
export const slices = {
  "bin gridops-reconciler": [
    ["::place_kept::", "::queued_jobs::", "::silent_machines::", "idle_eviction_tests::"],
    ["per_run_", "delete_during_start_tests::"],
  ],
};

/**
 * How many tests of a named slice run at once. A CI runner has 1.5 processors, which the test harness counts as one.
 * The rest slice keeps the harness's own number: it holds tests that read the shared log or allow a second of real time.
 */
const SLICE_THREADS = 2;

/**
 * Part -> its programs. Balanced by the seconds each program took in the job of 2026-12-23 on 4675c14 (in brackets where it took 10 or more),
 * and grouped by crate, so that a part compiles as little as it can.
 */
export const parts = {
  // The reconciler takes parts 1 and 4, cut so that each takes about as long (from the runs of 2026-12-25). Every part that holds a slice of
  // it builds the whole program, which takes as long as the slice's tests, so two slices share part 1. After part 4, CI runs its
  // delete_during_start_tests once more with the real API (#412).
  1: ["bin gridops-reconciler rest", "bin gridops-reconciler 1"],
  // about 660 s: gridops-api, and the test files of gridops-core
  2: [
    "bin gridops-api" /* 120 */,
    "test control_plane_contracts" /* 39 */,
    "test fleet_http" /* 413 */,
    "test api_tokens",
    "test builtin_host",
    "test cache_gate",
    "test cleanup_withheld_plan",
    "test fleet_agent_commands",
    "test fleet_agent_outcomes",
    "test fleet_capabilities",
    "test fleet_contracts",
    "test fleet_ended_placements",
    "test fleet_health_contract",
    "test fleet_health_schema",
    "test fleet_health_speed_check" /* 19 */,
    "test fleet_in_memory_tmp",
    "test fleet_inventory",
    "test fleet_io_pressure",
    "test fleet_protocol_versions",
    "test fleet_queries",
    "test fleet_query_contracts",
    "test fleet_queue_eligibility",
    "test fleet_registry",
    "test fleet_schema" /* 16 */,
    "test fleet_start_gate_cause",
    "test fleet_start_gate_lift",
    "test gitlab_contract",
    "test gitlab_live",
    "test gitlab_pool_fleet",
    "test gitlab_pools",
    "test gitlab_runner_script",
    "test per_run_modes_plan",
    "test per_run_places_plan",
    "test per_run_runners",
    "test per_run_settled_plan",
    "test pool_delete" /* 18 */,
    "test retention",
    "test unused_provider_images",
  ],
  // about 660 s: gridops-host-agent, the small crates, every library and the doc tests
  3: [
    "bin gridops-host-agent",
    "bin gridops-manager" /* 16 */,
    "bin gridops-tart-agent" /* 26 */,
    "test container_job",
    "test dispatch" /* 11 */,
    "test docker_gitlab" /* 21 */,
    "test docker_pull" /* 10 */,
    "test docker_runtime",
    "test git_cache" /* 262 */,
    "test go_prefetch",
    "test in_memory_tmp",
    "test io_probe",
    "test package_cache" /* 13 */,
    "test playwright_cache" /* 24 */,
    "test playwright_prefetch" /* 18 */,
    "test runner_cache" /* 13 */,
    "test sandbox_live",
    "test version",
    "test work_in_memory" /* 46 */,
    "lib gridops_agent",
    "lib gridops_core" /* 183 */,
    "lib gridops_host_agent",
    "doc gridops_agent",
    "doc gridops_core",
    "doc gridops_host_agent",
  ],
  4: ["bin gridops-reconciler 2"],
};

/** The names a program has in `parts`: its own, or one for each of its slices. */
export function partNames(program, sliced = slices) {
  const cut = Object.hasOwn(sliced, program) ? sliced[program] : undefined;
  return cut ? [...cut.map((_, i) => `${program} ${i + 1}`), `${program} rest`] : [program];
}

/** The test harness's arguments for each slice of `program`, by the slice's name. */
export function sliceFilters(program, sliced = slices) {
  const skip = (words) => words.flatMap((word) => ["--skip", word]);
  const lists = sliced[program];
  return new Map([...lists.map((words, i) => [`${program} ${i + 1}`, [...words, ...skip(lists.slice(0, i).flat())]]), [`${program} rest`, skip(lists.flat())]]);
}

/** What is wrong with a program's slices, one line each: `all` is its full list of tests, `bySlice` the list of each slice. */
export function sliceProblems(all, bySlice) {
  const errors = all.length === 0 ? ["the program lists no tests"] : [];
  const count = new Map(all.map((test) => [test, []]));
  if (count.size !== all.length) errors.push("the program lists a test twice");
  for (const [slice, tests] of bySlice) {
    if (tests.length === 0) errors.push(`${slice} holds no test`);
    for (const test of tests) {
      if (count.has(test)) count.get(test).push(slice);
      else errors.push(`${slice} holds ${test}, which the program does not list`);
    }
  }
  for (const [test, at] of count) if (at.length !== 1) errors.push(at.length === 0 ? `${test} is in no slice, so CI would not run it` : `${test} is in ${at.join(" and ")}: it must be in one`);
  return errors;
}

/** The workspace's packages with their targets, as cargo reads them. Compiles nothing. */
export function workspacePackages() {
  const ran = spawnSync("cargo", ["metadata", "--no-deps", "--locked", "--format-version", "1"], { cwd: root, encoding: "utf8", maxBuffer: 1 << 28 });
  if (ran.status !== 0) throw new Error(`cargo metadata failed: ${ran.stderr || ran.error}`);
  return JSON.parse(ran.stdout).packages;
}

/** Every program `cargo test --workspace` runs, as `{ name: "<lib|bin|test|doc> <target>", package }`. Throws on one it cannot place. */
export function testPrograms(packages) {
  const found = new Map();
  const add = (name, pkg) => {
    if (found.has(name)) throw new Error(`${name} is in both ${found.get(name)} and ${pkg}: cargo picks a program by its name alone, so give one of them another name`);
    found.set(name, pkg);
  };
  for (const { name: pkg, targets } of packages) {
    for (const { kind, name, test, doctest } of targets) {
      if (test) {
        if (!["lib", "bin", "test"].includes(kind[0])) throw new Error(`${pkg} has a ${kind[0]} target, ${name}, that is tested: teach scripts/rust-test-parts.mjs that kind`);
        add(`${kind[0]} ${name}`, pkg);
      }
      if (doctest) add(`doc ${name}`, pkg);
    }
  }
  return [...found].map(([name, pkg]) => ({ name, package: pkg }));
}

/** What is wrong with `parts` for these programs, one line each. */
export function problems(parts, programs, sliced = slices) {
  const where = new Map();
  for (const [part, names] of Object.entries(parts)) for (const name of names) where.set(name, [...(where.get(name) ?? []), part]);
  const named = programs.flatMap((p) => partNames(p.name, sliced).map((name) => ({ ...p, name })));
  const known = new Set(named.map((p) => p.name));
  const errors = named.filter((p) => !where.has(p.name)).map((p) => `${p.name} (crate ${p.package}) is in no part, so CI would not run it: add "${p.name}" to a part in scripts/rust-test-parts.mjs`);
  for (const [name, at] of where) {
    if (at.length > 1) errors.push(`${name} is in parts ${at.join(" and ")}: keep it in one`);
    if (!known.has(name)) errors.push(`part ${at[0]} names ${name}, which is no test program: remove it, or correct the name`);
  }
  return errors;
}

/**
 * The cargo commands that run `names`. Each is on the whole workspace, as the single job was, so that every crate is built with the same features.
 * Cargo has no option to name one library, and `--lib` also tests a library that switches testing off, so the other libraries are excluded.
 * That takes those crates out of the feature choice too. It changes nothing today: `cargo tree -e features` is the same with and without
 * gridops-reconciler, the one crate excluded. It would if an excluded crate ever asked a tested one for an optional feature.
 */
export function commands(names, packages) {
  const of = (kind) => names.filter((n) => n.startsWith(`${kind} `)).map((n) => n.slice(kind.length + 1));
  const base = ["test", "--workspace", "--locked"];
  const list = [];
  const picked = [...of("bin").flatMap((n) => ["--bin", n]), ...of("test").flatMap((n) => ["--test", n])];
  if (picked.length > 0) list.push([...base, ...picked]);
  for (const [kind, flag] of [["lib", "--lib"], ["doc", "--doc"]]) {
    const wanted = of(kind);
    if (wanted.length === 0) continue;
    const others = packages.filter((p) => p.targets.some((t) => t.kind[0] === "lib" && !wanted.includes(t.name))).map((p) => p.name).sort();
    list.push([...base, ...others.flatMap((name) => ["--exclude", name]), flag]);
  }
  return list;
}

/** The tests the built program lists with these harness arguments. */
function listTests(program, filter) {
  const args = ["test", "--workspace", "--locked", "--quiet", "--bin", program.slice("bin ".length), "--", "--list", "--format", "terse", ...filter];
  const ran = spawnSync("cargo", args, { cwd: root, encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "inherit"] });
  if (ran.status !== 0) throw new Error(`cargo ${args.join(" ")} failed: ${ran.error ?? `exit ${ran.status}`}`);
  return ran.stdout.split("\n").filter((line) => line.endsWith(": test")).map((line) => line.slice(0, -": test".length));
}

/** Runs one slice, after checking on the built program that every test is in exactly one slice. Returns the exit code. */
function runSlice(program, slice) {
  const filters = sliceFilters(program);
  const all = listTests(program, []);
  const bySlice = new Map([...filters].map(([name, filter]) => [name, listTests(program, filter)]));
  const errors = sliceProblems(all, bySlice);
  for (const error of errors) console.error(`error: ${error}`);
  if (errors.length > 0) return 1;
  console.log(`all ${all.length} tests of ${program} are in exactly one slice: ${[...bySlice].map(([name, tests]) => `${name.slice(program.length + 1)} has ${tests.length}`).join(", ")}`);
  const args = ["test", "--workspace", "--locked", "--bin", program.slice("bin ".length), "--", ...(slice === `${program} rest` ? [] : [`--test-threads=${SLICE_THREADS}`]), ...filters.get(slice)];
  console.log(`cargo ${args.join(" ")}`);
  return spawnSync("cargo", args, { cwd: root, stdio: "inherit" }).status ?? 1;
}

/** Runs every step, also after one that failed, so that no slice hides what the next would find. Returns the first exit code that is not 0. */
export function runAll(steps) {
  return steps.map((step) => step()).find((status) => status !== 0) ?? 0;
}

function main([command, part]) {
  const packages = workspacePackages();
  const programs = testPrograms(packages);
  const errors = problems(parts, programs);
  if (command === "check" && part === undefined) {
    for (const error of errors) console.error(`error: ${error}`);
    if (errors.length === 0) console.log(`all ${programs.length} Rust test programs are in exactly one of ${Object.keys(parts).length} parts`);
    return errors.length === 0 ? 0 : 1;
  }
  if (command === "run" && Object.hasOwn(parts, part ?? "")) {
    const cut = Object.keys(slices).flatMap((program) => partNames(program).map((slice) => ({ program, slice }))).filter(({ slice }) => parts[part].includes(slice));
    const failed = runAll(cut.map(({ program, slice }) => () => runSlice(program, slice)));
    if (failed !== 0) return failed;
    for (const args of commands(parts[part].filter((name) => !cut.some(({ slice }) => slice === name)), packages)) {
      console.log(`cargo ${args.join(" ")}`);
      const ran = spawnSync("cargo", args, { cwd: root, stdio: "inherit" });
      if (ran.status !== 0) return ran.status ?? 1;
    }
    return 0;
  }
  console.error("usage: node scripts/rust-test-parts.mjs check | run <part>");
  return 2;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exitCode = main(process.argv.slice(2));
