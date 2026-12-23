// The tests of scripts/rust-test-parts.mjs: every Rust test program runs in exactly one part of CI.
// Run with `node --test scripts/rust-test-parts.test.mjs` (needs cargo; compiles nothing).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import { commands, parts, problems, testPrograms, workspacePackages } from "./rust-test-parts.mjs";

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
    for (const { name } of programs) {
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
    assert.doesNotMatch(job("rust-tests"), /^    if:/m);
    assert.match(job("rust-tests"), /- name: Run Rust tests\n        env:\n          GRIDOPS_TEST_REQUIRE_TMPFS: "1"\n        run: /);
    for (const id of ["rust-checks", "rust-tests", "rust"]) assert.doesNotMatch(job(id), /continue-on-error/, id);
    assert.match(job("rust-tests"), /check-temp-leaks\.sh node scripts\/rust-test-parts\.mjs run \$\{\{ matrix\.part \}\}/);
    assert.match(job("rust-tests"), /GRIDOPS_TEST_REQUIRE_TMPFS: "1"/);
  });

  it("keeps one job with the old name, which needs every Rust job and runs even when one of them did not pass", () => {
    assert.equal(workflow.split("name: Rust format, lint, and tests\n").length, 2);
    const summary = job("rust");
    assert.match(summary, /^    name: Rust format, lint, and tests$/m);
    assert.match(summary, /^    needs: \[rust-checks, rust-tests\]$/m);
    assert.match(summary, /^    if: always\(\)$/m);
    assert.ok(summary.includes("CHECKS: ${{ needs.rust-checks.result }}\n          TESTS: ${{ needs.rust-tests.result }}\n"));
    assert.match(summary, /^          \[ "\$CHECKS" = success \] && \[ "\$TESTS" = success \]$/m);
  });
});
