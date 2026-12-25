// The tests of scripts/rust-test-parts.mjs: every Rust test program runs in exactly one part of CI.
// Run with `node --test scripts/rust-test-parts.test.mjs` (needs cargo; compiles nothing).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import { commands, partNames, parts, problems, runAll, sliceFilters, sliceProblems, slices, testPrograms, workspacePackages } from "./rust-test-parts.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const packages = workspacePackages();
const programs = testPrograms(packages);
const without = (name) => Object.fromEntries(Object.entries(parts).map(([part, names]) => [part, names.filter((n) => n !== name)]));

describe("the parts of the Rust tests", () => {
  it("hold every test program of the workspace exactly once", () => {
    assert.ok(programs.length > 0, "cargo lists the programs");
    assert.deepEqual(problems(parts, programs), []);
  });

  it("a program left out of every part is a problem, whichever it is", () => {
    assert.ok(programs.length > 0);
    for (const name of programs.flatMap((p) => partNames(p.name))) {
      const found = problems(without(name), programs);
      assert.equal(found.length, 1, name);
      assert.match(found[0], /is in no part/);
      assert.ok(found[0].includes(name), found[0]);
    }
  });

  it("a program in two parts, or a name that is no program, is a problem", () => {
    assert.match(problems({ ...parts, 9: ["test fleet_http"] }, programs).join("\n"), /test fleet_http is in parts 2 and 9/);
    assert.match(problems({ ...parts, 9: ["test gone"] }, programs).join("\n"), /part 9 names test gone, which is no test program/);
  });
});

describe("the slices of a program", () => {
  const program = "bin gridops-reconciler";
  // What the test harness does with its arguments: a test runs when it contains one of the words (or there are none) and no skipped word.
  const picks = (args, tests) => {
    const skipped = args.filter((_, i) => args[i - 1] === "--skip");
    const words = args.filter((word, i) => word !== "--skip" && args[i - 1] !== "--skip");
    return tests.filter((test) => (words.length === 0 || words.some((w) => test.includes(w))) && !skipped.some((w) => test.includes(w)));
  };

  it("are each in one part, and a sliced program is in no part as a whole", () => {
    assert.ok(Object.keys(slices).length > 0);
    for (const name of Object.keys(slices)) {
      assert.ok(programs.some((p) => p.name === name), name);
      assert.ok(!Object.values(parts).flat().includes(name), name);
      assert.match(problems({ ...parts, 9: [name] }, programs).join("\n"), /names bin .*, which is no test program/);
    }
  });

  it("take every test exactly once, also one that has words of two slices and one that has none", () => {
    const sliced = { p: [["::a::", "::b::"], ["per_run_"]] };
    const tests = ["per_run_tests::a::x", "per_run_tests::b::x", "per_run_tests::x", "tests::a::x", "tests::x", "fleet::per_run_tests::x"];
    const bySlice = new Map([...sliceFilters("p", sliced)].map(([name, args]) => [name, picks(args, tests)]));
    assert.deepEqual([...bySlice], [
      ["p 1", ["per_run_tests::a::x", "per_run_tests::b::x", "tests::a::x"]],
      ["p 2", ["per_run_tests::x", "fleet::per_run_tests::x"]],
      ["p rest", ["tests::x"]],
    ]);
    assert.deepEqual(sliceProblems(tests, bySlice), []);
  });

  it("pass the words of the earlier slices as skipped ones", () => {
    assert.deepEqual([...sliceFilters("p", { p: [["a"], ["b", "c"]] }).values()], [["a"], ["b", "c", "--skip", "a"], ["--skip", "a", "--skip", "b", "--skip", "c"]]);
    assert.deepEqual([...sliceFilters(program).keys()], partNames(program));
  });

  it("all run when a part holds more than one, also after one that fails, and the part then fails", () => {
    const ran = [];
    const step = (name, status) => () => (ran.push(name), status);
    assert.equal(runAll([step("a", 0), step("b", 101), step("c", 1), step("d", 0)]), 101);
    assert.deepEqual(ran, ["a", "b", "c", "d"]);
    assert.equal(runAll([step("e", 0)]), 0);
    assert.equal(runAll([]), 0);
  });

  it("a test in no slice, in two, unknown to the program, or an empty slice is a problem", () => {
    assert.deepEqual(sliceProblems(["x", "y"], new Map([["1", ["x"]], ["rest", ["y"]]])), []);
    assert.match(sliceProblems(["x", "y"], new Map([["1", ["x"]]])).join("\n"), /y is in no slice/);
    assert.match(sliceProblems(["x"], new Map([["1", ["x"]], ["rest", ["x"]]])).join("\n"), /x is in 1 and rest/);
    assert.match(sliceProblems(["x"], new Map([["1", ["x"]], ["rest", ["z"]]])).join("\n"), /rest holds z/);
    assert.match(sliceProblems(["x"], new Map([["1", ["x"]], ["rest", []]])).join("\n"), /rest holds no test/);
    assert.match(sliceProblems([], new Map()).join("\n"), /lists no tests/);
  });
});

describe("the programs cargo tests by default", () => {
  const pkg = (name, ...targets) => ({ name, targets });
  const target = (kind, name, test = true, doctest = false) => ({ kind: [kind], name, test, doctest });

  it("are libraries, binaries, test files and doc tests, without the ones that switch testing off", () => {
    const found = testPrograms([
      pkg("a", target("lib", "a", true, true), target("bin", "a-bin"), target("test", "http"), target("custom-build", "build-script-build", false)),
      pkg("b", target("lib", "b", false, false), target("bin", "b-bin", false)),
    ]);
    assert.deepEqual(found.map((p) => p.name).sort(), ["bin a-bin", "doc a", "lib a", "test http"]);
  });

  it("a kind of target this script does not know is refused, not left out", () => {
    assert.throws(() => testPrograms([pkg("a", target("bench", "speed"))]), /bench/);
  });

  it("the same name in two packages is refused: cargo would run both", () => {
    assert.throws(() => testPrograms([pkg("a", target("test", "http")), pkg("b", target("test", "http"))]), /test http.*a and b/);
  });
});

describe("the cargo commands of a part", () => {
  it("name each program of the part, on the whole workspace, so that features are the ones of a full run", () => {
    assert.deepEqual(commands(["bin gridops-api", "test fleet_http"], packages), [
      ["test", "--workspace", "--locked", "--bin", "gridops-api", "--test", "fleet_http"],
    ]);
  });

  it("libraries and doc tests get a command of their own, which leaves out every other library", () => {
    const [libs, docs] = commands(["lib gridops_core", "doc gridops_core"], packages);
    const others = ["gridops-agent", "gridops-host-agent", "gridops-reconciler"].flatMap((name) => ["--exclude", name]);
    assert.deepEqual(libs, ["test", "--workspace", "--locked", ...others, "--lib"]);
    assert.deepEqual(docs, ["test", "--workspace", "--locked", ...others, "--doc"]);
  });
});

describe("the CI workflow", () => {
  const workflow = readFileSync(join(root, ".github/workflows/ci.yml"), "utf8");
  const job = (id) => new RegExp(`^  ${id}:\\n((?:    .*\\n|\\n|  *#.*\\n)+)`, "m").exec(workflow)?.[1] ?? "";

  it("runs every part, and nothing in it can skip one or let it fail unseen", () => {
    const matrix = `    strategy:\n      fail-fast: false\n      matrix:\n        part: [${Object.keys(parts).join(", ")}]\n    runs-on: `;
    assert.ok(job("rust-tests").includes(matrix), "the matrix holds every part and nothing else");
    // One condition may skip them all: a push whose pull request's run tested the same files (#467).
    assert.deepEqual(job("rust-tests").match(/^    if:.*/gm), ["    if: ${{ !cancelled() && needs.reuse.outputs.skip != 'true' }}"]);
    assert.match(job("rust-tests"), /- name: Run Rust tests\n        env:\n          GRIDOPS_TEST_REQUIRE_TMPFS: "1"\n        run: /);
    for (const id of ["rust-checks", "rust-tests", "rust"]) assert.doesNotMatch(job(id), /continue-on-error/, id);
    assert.match(job("rust-tests"), /check-temp-leaks\.sh node scripts\/rust-test-parts\.mjs run \$\{\{ matrix\.part \}\}/);
    assert.match(job("rust-tests"), /GRIDOPS_TEST_REQUIRE_TMPFS: "1"/);
  });

  it("runs the tests of a deletion during a start with the real API too, in the part that has built them", () => {
    const step = /      - name: Test deletions during a start with the real API\n((?:        .*\n)+)/.exec(job("rust-tests"))?.[1] ?? "";
    const part = /^        if: matrix\.part == (\d)$/m.exec(step)?.[1];
    // With a test beside the program, cargo builds with the features of the tests; it must be one that exists.
    const beside = /^          cargo build --workspace --locked --bin gridops-api --test (\w+)\n          export GRIDOPS_TEST_API_BIN="\$PWD\/target\/debug\/gridops-api"$/m.exec(step)?.[1];
    assert.ok(programs.some((p) => p.name === `test ${beside}`), `test ${beside}`);
    const [, bin, filter] = /check-temp-leaks\.sh cargo test --workspace --locked --bin (\S+) -- (\S+) --include-ignored/.exec(step) ?? [];
    // The slice that takes each of them: the first with a word in its name, else the rest. It is one slice for all, and in the step's part.
    const source = readFileSync(join(root, `crates/${bin}/src/${filter.replace("::", ".rs")}`), "utf8");
    const names = [...source.matchAll(/^async fn (\w+)\(/gm)].map((found) => `${filter}${found[1]}`);
    const taking = partNames(`bin ${bin}`);
    const at = names.map((name) => slices[`bin ${bin}`].findIndex((words) => words.some((word) => name.includes(word))));
    const [slice, ...others] = new Set(at.map((index) => taking.at(index)));
    assert.deepEqual(others, [], "the tests are in one slice");
    assert.ok(parts[part].includes(slice), `part ${part} runs ${slice}`);
    // A filter that matches nothing passes: the tests are there, and so is the one that needs the API.
    assert.equal(source.match(/^#\[ignore = "needs GRIDOPS_TEST_API_BIN/gm)?.length, 1);
  });

  it("keeps one job with the old name, which needs every Rust job and runs even when one of them did not pass", () => {
    assert.equal(workflow.split("name: Rust format, lint, and tests\n").length, 2);
    const summary = job("rust");
    assert.match(summary, /^    name: Rust format, lint, and tests$/m);
    assert.match(summary, /^    needs: \[reuse, rust-checks, rust-tests\]$/m);
    assert.match(summary, /^    if: \$\{\{ always\(\) && needs\.reuse\.outputs\.skip != 'true' \}\}$/m);
    assert.ok(summary.includes("CHECKS: ${{ needs.rust-checks.result }}\n          TESTS: ${{ needs.rust-tests.result }}\n"));
    assert.match(summary, /^          \[ "\$CHECKS" = success \] && \[ "\$TESTS" = success \]$/m);
  });
});
