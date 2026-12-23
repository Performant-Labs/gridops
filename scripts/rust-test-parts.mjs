// CI runs the Rust tests in parts, each in a job of its own. This file says which test program is in
// which part, runs one part, and finds a program that is in no part or in two.
//
//   node scripts/rust-test-parts.mjs check      exit 1 unless every test program is in exactly one part
//   node scripts/rust-test-parts.mjs run <part> run that part's tests with cargo
//
// A NEW TEST FILE (crates/<crate>/tests/<name>.rs) needs one line below: "test <name>", in the part that
// holds its crate's other files. New tests inside a program that is already listed need nothing.
//
// The programs come from cargo itself (`cargo metadata`), so a new one cannot be missed. Node builtins only.
import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Part -> its programs. Balanced by the seconds each program took in the job of 2026-12-23 on 4675c14 (in brackets where it took 10 or more),
 * and grouped by crate, so that a part compiles as little as it can.
 */
export const parts = {
  // 863 s
  1: ["bin gridops-reconciler" /* 863 */],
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
};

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
export function problems(parts, programs) {
  const where = new Map();
  for (const [part, names] of Object.entries(parts)) for (const name of names) where.set(name, [...(where.get(name) ?? []), part]);
  const known = new Set(programs.map((p) => p.name));
  const errors = programs.filter((p) => !where.has(p.name)).map((p) => `${p.name} (crate ${p.package}) is in no part, so CI would not run it: add "${p.name}" to a part in scripts/rust-test-parts.mjs`);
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
    for (const args of commands(parts[part], packages)) {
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
