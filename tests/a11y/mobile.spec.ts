/**
 * #269 (epic #268): every screen at phone width (360 and 390 px), light and dark, in each of its
 * states (empty, loaded, a row expanded, a dialog open), checked for what a script can check: no sideways
 * scrolling, targets of at least 24 px (WCAG 2.2 2.5.8), no text under 11 px, no text squeezed
 * into a sliver, no ellipsis hiding text that has no other form (nor text squeezed out of sight),
 * and no `title` saying what the screen doesn't, since a phone can't hover. After each state,
 * Escape (or the state's `close`) must close what it opened. The checks are in `mobile-checks.ts`; `mobile-checks.spec.ts`
 * shows each one catching its problem.
 *
 * One entry per route in `src/routes`. A screen that fails today is `fixme` with the epic issue
 * that fixes it, and that issue turns its check on. The data is the API answers in
 * `api-fixtures.json`, recorded from the #204 walkthrough seed plus `seed-screens.py` (the recipe
 * is in `README.md`).
 *
 * `GRIDOPS_MOBILE_SHOTS=<dir>` saves screenshots of every screen and state into `<dir>` (outside
 * the repository), in segments, since the app scrolls inside a panel. `GRIDOPS_MOBILE_ALL=1` runs
 * the fixme'd screens too, to see what they still fail.
 */
import { mkdirSync } from "node:fs";

import { expect, test, type Page } from "@playwright/test";

import { type EditAnswer, open, Replaced, saveRecordingAfterAll, type Role, type Theme } from "./api";
import { HELD_MARK, HELD_RUNNER, heldPlaces } from "./held-places";
import { findMobileProblems, saveScreens } from "./mobile-checks";

const SHOTS = process.env.GRIDOPS_MOBILE_SHOTS;
const RUN_ALL = Boolean(process.env.GRIDOPS_MOBILE_ALL);
const WIDTHS = [360, 390] as const;
const THEMES: Theme[] = ["light", "dark"];

const POOL = "/runner-pools/0f000004-0000-4000-8000-000000000001";
const HOST_I = "/fleet/machines/0f000001-0000-4000-8000-000000000001";

/** `close` stands in for Escape, for a dialog that ignores it on purpose (a secret shown once). */
type State = { name: string; act: (page: Page) => Promise<void>; close?: (page: Page) => Promise<void> };
type Screen = {
  /** The epic issue that owns the screen. */
  issue: number;
  /** The route file in `src/routes`. */
  route: string;
  path: string;
  /** A selector that is visible once the screen has loaded. */
  ready: string;
  /** Where the path lands, when the route redirects. */
  lands?: string;
  /** Who is signed in; the administrator unless said. */
  role?: Role;
  /** Tells apart two entries for one route, as in "empty". */
  variant?: string;
  states?: State[];
  /** Failing today: the check is `fixme` until `issue` fixes it. */
  fixme?: boolean;
  /** Changes the recorded answers, for data the recording lacks. */
  edit?: EditAnswer;
};

const heading = (text: string) => `h1:has-text("${text}"):visible`;

/** Clicks the first `name` button and waits for `expanded` (or a dialog) to show. */
const expand = (name: string | RegExp): State["act"] => async (page) => {
  const button = page.getByRole("button", { name }).first();
  await button.click();
  await expect(button).toHaveAttribute("aria-expanded", "true");
};
const dialog = (name: string | RegExp): State["act"] => async (page) => {
  await page.getByRole("button", { name }).first().click();
  await expect(page.getByRole("dialog").first()).toBeVisible();
  await page.waitForLoadState("networkidle");
};

/**
 * Creates an API token, answered here with a made-up token (no secret is recorded or real), and
 * waits for the dialog that shows its secret once.
 */
const createToken: State["act"] = async (page) => {
  const secret = `gat_${"Ab1-_x9Z".repeat(5)}Ab0`;
  await page.route(/\/api\/v1\/.*api-tokens/, async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const now = await page.evaluate(() => Date.now());
    const iso = (ms: number) => new Date(ms).toISOString();
    await route.fulfill({ status: 201, json: {
      id: "0f0000aa-0000-4000-8000-000000000001", name: "ci deploy", displayPrefix: secret.slice(4, 12), scopes: ["fleet:read"],
      createdAt: iso(now), expiresAt: iso(now + 90 * 24 * 3_600_000), lastUsedAt: null, revokedAt: null, tokenSecret: secret,
    } });
  });
  await page.locator("#api-token-name").fill("ci deploy");
  const scope = page.locator('[id="api-token-scope-fleet:read"]');
  if ((await scope.getAttribute("aria-checked")) !== "true") await scope.click();
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByRole("dialog")).toContainText("ci deploy");
};

/**
 * The Overview with what the recording lacks (#271): activity with long messages, machine
 * performance with and without a speed, and enough kinds of failure to fill a tile's hint.
 * Made up here, as the rest of the fixtures are.
 */
const busyOverview: EditAnswer = (path, body) => {
  // By path alone, so a change to the query doesn't drop the data; the state below checks it shows.
  const pathname = path.split("?")[0];
  if (pathname === "/api/v1/agent-runs") {
    const runs = body as { items: { title: string | null }[] };
    if (runs.items[0]) runs.items[0].title = "Pin the flaky snapshot test's clock to a fixed time zone so it passes in CI";
    return runs;
  }
  if (pathname !== "/api/v1/overview") return body;
  const overview = body as { recordedAt?: string; machines: unknown; activity: unknown; slo: { failures: unknown } };
  const at = (minutesAgo: number) => new Date(Date.now() - minutesAgo * 60_000).toISOString();
  overview.slo.failures = [{ reason: "failure", count: 12 }, { reason: "startup_failure", count: 3 }, { reason: "timed_out", count: 2 }, { reason: "action_required", count: 1 }];
  overview.machines = { windowDays: 7, items: [
    { id: HOST_I.split("/").pop(), name: "host-i", os: "linux", architecture: "x64", jobs: 42, succeeded: 40, failed: 2, medianSeconds: 312, relativePercent: 82, comparedJobs: 17, fastest: true },
    { id: "0f000001-0000-4000-8000-000000000002", name: "host-c", os: "macos", architecture: "arm64", jobs: 2, succeeded: 2, failed: 0, medianSeconds: 540, relativePercent: null, comparedJobs: 0, fastest: false },
  ] };
  overview.activity = [
    { id: "activity-1", level: "error", event: "runner_start_failed", message: "The runner on host-c did not register with GitHub within 5 minutes; the machine was left out of new placements.", runnerId: "0f000003-0000-4000-8000-000000000001", poolId: null, createdAt: at(4) },
    { id: "activity-2", level: "warning", event: "pool_scaled", message: "linux-docker asked for 3 runners for 3 queued jobs but the fleet has room for 2.", runnerId: null, poolId: POOL.split("/").pop(), createdAt: at(12) },
    { id: "activity-3", level: "info", event: "runner_assigned", message: "unit tests in acme/app (CI) went to host-i.", runnerId: null, poolId: null, createdAt: at(30) },
  ];
  return overview;
};

/**
 * The repository list (#277). It comes from GitHub, which the seeded API can't reach, so the
 * recording holds a 500; these made-up repositories stand in, with a long name among them.
 */
const githubRepositories: EditAnswer = (path, body) => {
  if (path.split("?")[0] !== "/api/v1/repositories") return body;
  const repository = (id: number, accountLogin: string, name: string, poolCount: number, runCount: number) => ({
    id, fullName: `${accountLogin}/${name}`, private: id % 2 === 0, archived: false, defaultBranch: "main",
    htmlUrl: `https://github.com/${accountLogin}/${name}`, permission: "admin", connected: true, lastSyncedAt: new Date(Date.now() - 600_000).toISOString(),
    installationId: 7, accountLogin, accountType: "Organization", repositorySelection: "all", poolCount, runCount,
    lastRunAt: runCount ? new Date(Date.now() - 3_600_000).toISOString() : null,
  });
  const items = [
    repository(101, "acme", "app", 1, 42),
    repository(102, "acme", "infrastructure-terraform-modules-for-every-environment", 0, 0),
    repository(103, "acme-research", "gpu-training", 2, 7),
  ];
  return new Replaced(200, { authenticated: true, items, total: items.length, page: 1, perPage: 50, query: "" });
};

/** Opens a confirmation (GridOps' own dialog) with the first `name` button. */
const confirmation = (name: string | RegExp): State["act"] => async (page) => {
  await page.getByRole("button", { name, disabled: false }).first().click();
  await expect(page.locator('[role="alertdialog"]:visible, [role="dialog"]:visible').first()).toBeVisible();
};

const pathOf = (path: string) => path.split("?")[0] ?? path;
const at = (minutesAgo: number) => new Date(Date.parse("2026-11-26T20:15:00Z") - minutesAgo * 60_000).toISOString();

/** A made-up machine name long enough to wrap (#272); the recorded one, "host-i", is too short to show a cut. */
const LONG_MACHINE = "host-i-build-and-test-machine-in-the-second-rack";
const AGENT_LINE = `runner 0a000004 failed to pull ghcr.io/acme/very-long-image-name-used-by-the-integration-suite:${"0123456789abcdef".repeat(4)}; retrying in 30s`;

/** The machine's page with a long name and agent log lines that need wrapping (#272). Made up. */
const longMachine: EditAnswer = (path, body) => {
  const pathname = pathOf(path);
  if (pathname === `/api/v1${HOST_I.replace("/fleet/machines", "/fleet/hosts")}`) {
    const host = body as { item: { name: string } };
    host.item.name = LONG_MACHINE;
    return host;
  }
  if (pathname === `/api/v1${HOST_I.replace("/fleet/machines", "/fleet/hosts")}/logs`) {
    const levels = ["error", "warn", "info"] as const;
    return { items: levels.map((level, index) => ({ id: index + 1, loggedAt: Date.parse(at(index + 1)), level, target: "gridops_host_agent::runner", message: AGENT_LINE })) };
  }
  return body;
};

const START_GATE = "4 runner starts failed here in the last hour, so GridOps sends new runners to other machines for now.";

/** The machine list with every badge a machine can have, and a long name (#272). Made up. */
const busyFleet: EditAnswer = (path, body) => {
  if (pathOf(path) !== "/api/v1/fleet/hosts") return body;
  const list = body as { items: Array<Record<string, unknown>> };
  const host = list.items[0];
  if (host) Object.assign(host, {
    name: LONG_MACHINE, failedPlacementsLastHour: 5,
    startGate: { failures: 4, windowMinutes: 60, since: at(50), until: at(-10), message: START_GATE },
  });
  return list;
};

const TART_IMAGE = "ghcr.io/cirruslabs/macos-sequoia-xcode:16.2-made-up-tag-long-enough-to-wrap";

/** The pool with a Tart platform, so its Base VM line shows (#273). Made up. */
const tartPool: EditAnswer = (path, body) => {
  if (pathOf(path) !== `/api/v1${POOL}`) return body;
  return { ...(body as object), providers: ["docker", "tart"], macosRuntime: "vm", tartImage: TART_IMAGE };
};

/** Every reason a job waits, with long names, as made-up queued jobs (#274). */
const everyQueueReason: EditAnswer = (path, body) => {
  if (pathOf(path) !== "/api/v1/overview/queued-jobs") return body;
  const page = body as { items: Array<Record<string, unknown>>; total: number };
  const template = page.items[0];
  if (!template) return body;
  const job = (id: number, waitingReason: string, extra: Record<string, unknown> = {}) => ({
    ...template, id, runId: id, waitingReason, name: `integration tests (shard ${id % 10} of 8, with the browser matrix)`,
    repository: "acme/infrastructure-terraform-modules-for-every-environment", workflow: "Nightly end-to-end and upgrade checks", ...extra,
  });
  page.items = [
    job(970001, "waiting_for_runner"),
    job(970002, "runner_starting"),
    job(970003, "pool_at_capacity"),
    job(970004, "manual_pool"),
    job(970005, "pool_not_visible", { matchedPool: null }),
    job(970006, "no_matching_pool", { matchedPool: null, labels: ["self-hosted", "gpu-a100-80gb"], missingLabels: ["gpu-a100-80gb"] }),
    job(970007, "no_matching_pool", { matchedPool: null, missingLabels: [] }),
  ];
  page.total = page.items.length;
  return page;
};

const LONG_WORKFLOW = "Nightly end-to-end, upgrade and migration checks";
const LONG_BRANCH = "feature/make-the-remaining-screens-readable-on-a-phone";
const LONG_JOB = "integration tests (shard 3 of 8, with the browser matrix)";
const LOG_LINE = `Error: expected ${"0123456789".repeat(14)} to equal the snapshot in tests/e2e/__snapshots__/checkout-flow.spec.ts.snap`;

/** One job's log: steps, annotations and lines longer than a phone (#275). Made up. */
const jobLog = (jobId: number) => ({
  id: jobId, runId: 960002, runNumber: 960002, workflowName: LONG_WORKFLOW, repository: "acme/infrastructure-terraform-modules-for-every-environment",
  name: LONG_JOB, status: "completed", conclusion: "failure", startedAt: at(12), completedAt: at(2), source: "github", truncated: false,
  metadataWarning: null, hiddenDiagnosticLines: 0, lineCount: 4,
  annotations: [{ level: "error", message: LOG_LINE, stepNumber: 2, stepName: "Run the end-to-end suite against every supported browser" }],
  steps: [
    { number: 1, name: "Set up job", status: "completed", conclusion: "success", startedAt: at(12), completedAt: at(11), lines: [{ timestamp: null, text: "Runner name: testdata-runner-1000960002", level: "output" }] },
    { number: 2, name: "Run the end-to-end suite against every supported browser", status: "completed", conclusion: "failure", startedAt: at(11), completedAt: at(2), lines: [
      { timestamp: null, text: "npx playwright test --project=chromium --project=firefox --project=webkit --reporter=line", level: "command" },
      { timestamp: null, text: LOG_LINE, level: "error" },
      { timestamp: null, text: `    at ${"node_modules/@playwright/test/lib/".repeat(3)}worker.js:123:45`, level: "output" },
    ] },
  ],
});

/** Workflow runs, a run's page and its log, with long names and a prioritised run (#275). Made up. */
const longRuns: EditAnswer = (path, body) => {
  const pathname = pathOf(path);
  if (pathname === "/api/v1/workflow-runs") {
    const page = body as { items: Array<Record<string, unknown>> };
    if (page.items[0]) Object.assign(page.items[0], { prioritised: true, waitingJobs: 2, workflowName: LONG_WORKFLOW, headBranch: LONG_BRANCH, repository: "acme/infrastructure-terraform-modules-for-every-environment" });
    return page;
  }
  if (pathname === "/api/v1/workflow-runs/960002") {
    const run = body as { jobs: Array<Record<string, unknown>> } & Record<string, unknown>;
    Object.assign(run, { workflowName: LONG_WORKFLOW, headBranch: LONG_BRANCH, repository: "acme/infrastructure-terraform-modules-for-every-environment" });
    if (run.jobs[0]) run.jobs[0].name = LONG_JOB;
    return run;
  }
  if (/^\/api\/v1\/workflow-jobs\/\d+\/logs$/.test(pathname)) return jobLog(Number(pathname.split("/")[4]));
  return body;
};

/** Live logs with a long job in the list, and its log (#275). Made up; the recording has none. */
const liveLogs: EditAnswer = (path, body) => {
  const pathname = pathOf(path);
  if (pathname === "/api/v1/log-streams") {
    const item = {
      id: "a11y-log-1", runnerId: "0a000004-0000-4000-8000-0000000ea602", name: "testdata-runner-1000960002", status: "online", busy: false,
      containerId: null, updatedAt: at(2), poolName: "linux-docker", repository: "acme/infrastructure-terraform-modules-for-every-environment",
      kind: "archive", jobId: 960002, runId: 960002, jobName: LONG_JOB, jobStatus: "completed", jobConclusion: "failure", runNumber: 960002,
      workflowName: LONG_WORKFLOW, machine: { id: HOST_I.split("/").pop(), name: LONG_MACHINE, os: "linux", architecture: "x64", runtime: "docker" },
    };
    return { authenticated: true, items: [item], page: 1, perPage: 25, total: 1 };
  }
  return longRuns(path, body);
};

/** The job categories preview with a filled "Most common in other" (#279). Made up. */
const categoriesPreview: EditAnswer = (path, body) => {
  if (pathOf(path) !== "/api/v1/settings/job-categories/preview") return body;
  return { ...(body as object), other: [
    { name: LONG_JOB, jobs: 31 }, { name: "notify-the-release-channel-when-a-tag-is-pushed", jobs: 12 }, { name: "lint", jobs: 4 },
  ] };
};

/** Opens each platform's form in Add connection, checks it, and goes back (#279). */
const everyConnectionForm: State["act"] = async (page) => {
  await dialog("Add connection")(page);
  const chooser = page.getByRole("dialog");
  const platforms = await chooser.locator("button.text-left .font-medium").allInnerTexts();
  expect(platforms.length).toBeGreaterThan(0);
  for (const platform of platforms) {
    await chooser.getByRole("button", { name: new RegExp(`^${platform}`) }).click();
    await expect(chooser.getByRole("button", { name: "Back" })).toBeVisible();
    await expectReadableOnPhone(page, `Add connection › ${platform}`);
    await chooser.getByRole("button", { name: "Back" }).click();
  }
};

export const SCREENS: Screen[] = [
  // #270: the app shell, navigation and sign-in.
  { issue: 270, route: "login.tsx", path: "/login", ready: heading("Log in to GridOps"), role: "anonymous" },
  { issue: 270, route: "_app.tsx", path: "/queued-jobs", ready: heading("Queued jobs"), states: [{ name: "navigation open", act: dialog("Open navigation") }] },
  { issue: 270, route: "settings.tsx", path: "/settings/general", ready: heading("General"), states: [{ name: "settings navigation open", act: dialog("Open navigation") }] },
  // #271: the Overview.
  { issue: 271, route: "_app/index.tsx", path: "/", ready: heading("Overview"), states: [{
    // A section's controls wrap below its heading on a phone rather than squeezing it onto two lines.
    name: "section headings on one line",
    act: async (page) => {
      const wrapped = await page.locator("#main h2:visible").evaluateAll((headings) => headings
        .filter((h2) => h2.getBoundingClientRect().height > parseFloat(getComputedStyle(h2).lineHeight) * 1.5)
        .map((h2) => h2.textContent));
      expect(wrapped).toEqual([]);
    },
  }] },
  { issue: 271, route: "_app/index.tsx", path: "/", ready: heading("Overview"), variant: "busy", edit: busyOverview, states: [{
    // A machine's speed is explained in a hover tooltip on a wider screen; a phone shows it. The
    // other edited data is checked to show too, so a request the edit stops matching fails here.
    name: "machine speed explained",
    act: async (page) => {
      await expect(page.getByText("Pin the flaky snapshot test's clock to a fixed time zone so it passes in CI")).toBeVisible();
      await expect(page.getByText("The runner on host-c did not register with GitHub")).toBeVisible();
      await expect(page.getByText("12 failed")).toBeVisible();
      await expect(page.getByText("Takes 82% of the usual time, compared on 17 jobs")).toBeVisible();
      await expect(page.getByText("Needs 3 successful jobs that also ran on another machine")).toBeVisible();
    },
  }] },
  // #272: fleet machines and a machine's page.
  { issue: 272, route: "_app/fleet.index.tsx", path: "/fleet", ready: heading("Machines"), states: [{ name: "add machine open", act: dialog("Add machine") }] },
  { issue: 272, route: "_app/fleet.index.tsx", path: "/fleet", ready: heading("Machines"), variant: "every badge", edit: busyFleet, states: [{ name: "why it takes no runners", act: async (page) => {
    // The start gate's message is a hover title on a wider screen; a phone shows it under the badges.
    await expect(page.getByText(START_GATE)).toBeVisible();
    await expect(page.getByText("5 failed in the last hour").first()).toBeVisible();
  } }] },
  { issue: 272, route: "_app/fleet.machines.$hostId.tsx", path: HOST_I, ready: heading("host-i"), states: [{ name: "agent log open", act: dialog("Agent log") }] },
  { issue: 272, route: "_app/fleet.machines.$hostId.tsx", path: HOST_I, ready: heading(LONG_MACHINE), variant: "long", edit: longMachine, states: [{ name: "agent log open", act: async (page) => {
    await dialog("Agent log")(page);
    await expect(page.getByRole("dialog").getByText(AGENT_LINE).first()).toBeVisible();
  } }] },
  // #273: runner pools.
  { issue: 273, route: "_app/runner-pools.index.tsx", path: "/runner-pools", ready: heading("Runner pools") },
  { issue: 273, route: "_app/runner-pools.new.tsx", path: "/runner-pools/new", ready: heading("New pool") },
  { issue: 273, route: "_app/runner-pools.$poolId.tsx", path: POOL, ready: heading("linux-docker") },
  { issue: 273, route: "_app/runner-pools.$poolId.index.tsx", path: POOL, ready: heading("linux-docker") },
  { issue: 273, route: "_app/runner-pools.$poolId.index.tsx", path: POOL, ready: `#main :text-is("${TART_IMAGE}"):visible`, variant: "tart" , edit: tartPool },
  { issue: 273, route: "_app/runner-pools.$poolId.activity.tsx", path: `${POOL}/activity`, ready: heading("linux-docker") },
  { issue: 273, route: "_app/runner-pools.$poolId.settings.tsx", path: `${POOL}/settings`, ready: heading("linux-docker") },
  // #274: runners and queued jobs.
  { issue: 274, route: "_app/runners.tsx", path: "/runners", ready: heading("Runners") },
  { issue: 274, route: "_app/queued-jobs.tsx", path: "/queued-jobs", ready: heading("Queued jobs") },
  { issue: 274, route: "_app/queued-jobs.tsx", path: "/queued-jobs", ready: heading("Queued jobs"), variant: "every reason", edit: everyQueueReason, states: [{ name: "why each job waits", act: async (page) => {
    // Each reason's explanation is a hover title on a wider screen; a phone shows it under the job.
    await expect(page.locator("[data-reason-hint]:visible")).toHaveCount(7);
    await expect(page.getByText("Its pool has room and will start or free a runner for it.")).toBeVisible();
  } }] },
  // #448: a runner that keeps a place GitHub gives no answer about.
  { issue: 448, route: "_app/runners.tsx", path: "/runners", ready: `#main :text-is("${HELD_MARK}"):visible`, variant: "place held", edit: heldPlaces, states: [{ name: "the runner's details open", act: dialog(`Show details for ${HELD_RUNNER}`) }] },
  { issue: 448, route: "_app/runner-pools.$poolId.activity.tsx", path: `${POOL}/activity`, ready: '#main :text-is("GitHub gives no answer"):visible', variant: "place held", edit: heldPlaces, states: [{ name: "the steps open", act: dialog("How to clear it by hand") }] },
  { issue: 448, route: "_app/runner-pools.$poolId.settings.tsx", path: `${POOL}/settings`, ready: '#main :text-is("1 place is held by a runner GitHub gives no answer about"):visible', variant: "place held", edit: heldPlaces },
  // #275: workflow runs, a run's page and live logs.
  { issue: 275, route: "_app/workflow-runs.index.tsx", path: "/workflow-runs", ready: heading("Workflow runs") },
  { issue: 275, route: "_app/workflow-runs.index.tsx", path: "/workflow-runs", ready: heading("Workflow runs"), variant: "long", edit: longRuns, states: [{ name: "waiting and priority shown", act: async (page) => {
    // Their columns are hidden on a phone, so the run's second line says them.
    await expect(page.getByText("· 2 waiting")).toBeVisible();
    await expect(page.getByText("· Priority")).toBeVisible();
  } }] },
  { issue: 275, route: "_app/workflow-runs.$runId.tsx", path: "/workflow-runs/960002", ready: "h1" },
  { issue: 275, route: "_app/workflow-runs.$runId.tsx", path: "/workflow-runs/960002", ready: `h1:has-text("${LONG_WORKFLOW}"):visible`, variant: "long", edit: longRuns, states: [{ name: "a job's log open", act: async (page) => {
    await dialog(/^Show logs for/)(page);
    await expect(page.getByRole("dialog").getByText(LOG_LINE).first()).toBeVisible();
  } }] },
  { issue: 275, route: "_app/live-logs.tsx", path: "/live-logs", ready: heading("Live logs") },
  { issue: 275, route: "_app/live-logs.tsx", path: "/live-logs", ready: `#main :text-is("${LONG_JOB}"):visible`, variant: "long", edit: liveLogs, states: [{ name: "a log open", act: async (page) => {
    await page.getByRole("button", { name: LONG_JOB }).click();
    await expect(page.getByText(LOG_LINE).first()).toBeVisible();
    await page.getByRole("button", { name: "Run the end-to-end suite against every supported browser" }).first().waitFor();
  } }] },
  // #276: agent runs.
  { issue: 276, route: "_app/agent-runs.tsx", path: "/agent-runs", ready: heading("Agent runs"), states: [{ name: "run open", act: async (page) => {
      await dialog(/^Show agent run for/)(page);
      // The edited stage shows, so a request the edit stops matching fails here.
      await expect(page.getByRole("dialog")).toContainText("running the repository's tests");
    } }],
    // A stage longer than the recorded one, as the agent reports them: the run's sheet must show it whole.
    edit: (path, body) => path.startsWith("/api/v1/agent-runs") && body && typeof body === "object"
      ? { ...body, ...("stage" in body ? { stage: "running the repository's tests" } : {}), ...("items" in body ? { items: (body as { items: object[] }).items.map((item) => ("stage" in item && (item as { stage: unknown }).stage ? { ...item, stage: "running the repository's tests" } : item)) } : {}) }
      : body },
  // #277: repositories, platform connections and webhooks.
  { issue: 277, route: "_app/repositories.tsx", path: "/repositories", ready: '#main :text-is("infrastructure-terraform-modules-for-every-environment"):visible', edit: githubRepositories },
  { issue: 277, route: "_app/platform-connections.tsx", path: "/platform-connections", lands: "/settings/connections", ready: 'h2:has-text("Connections")' },
  { issue: 277, route: "settings.connections.tsx", path: "/settings/connections", ready: 'h2:has-text("Connections")', states: [
    { name: "add connection open", act: dialog("Add connection") },
    { name: "each platform's form", act: everyConnectionForm },
  ] },
  { issue: 277, route: "settings.github.tsx", path: "/settings/github", lands: "/settings/connections", ready: 'h2:has-text("Connections")' },
  { issue: 277, route: "settings.integrations.tsx", path: "/settings/integrations", lands: "/settings/connections", ready: 'h2:has-text("Connections")' },
  { issue: 277, route: "_app/webhooks.tsx", path: "/webhooks", ready: heading("Webhooks"), states: [{ name: "a delivery inspected", act: dialog(/^Inspect delivery/) }] },
  // #278: the audit log.
  { issue: 278, route: "_app/audit-log.tsx", path: "/audit-log", ready: heading("Audit log"), states: [{ name: "an event expanded", act: expand("Toggle event details") }] },
  // #279: settings.
  { issue: 279, route: "settings.index.tsx", path: "/settings", lands: "/settings/general", ready: heading("General") },
  { issue: 279, route: "settings.general.tsx", path: "/settings/general", ready: heading("General"), edit: categoriesPreview, states: [{ name: "preview filled", act: async (page) => {
    await expect(page.getByText("notify-the-release-channel-when-a-tag-is-pushed")).toBeVisible();
    await expect(page.getByText("The number beside each rule")).toBeVisible();
  } }] },
  { issue: 279, route: "settings.preferences.tsx", path: "/settings/preferences", ready: heading("Preferences") },
  { issue: 279, route: "settings.members.tsx", path: "/settings/members", ready: heading("Members"), states: [{ name: "a role change confirmed", act: confirmation(/^Make (admin|member)$/) }] },
  { issue: 279, route: "settings.api-tokens.tsx", path: "/settings/api-tokens", ready: heading("API tokens"), states: [
    { name: "a revoke confirmed", act: confirmation(/^Revoke /) },
    // The secret is shown once, so its dialog ignores Escape and closes only by its button.
    { name: "a new token's secret shown", act: createToken, close: (page) => page.getByRole("dialog").getByRole("button", { name: /stored it, close/ }).click() },
  ] },
  { issue: 279, route: "settings.runner-host.tsx", path: "/settings/runner-host", ready: heading("Runner host") },
  { issue: 279, route: "settings.ai.tsx", path: "/settings/ai", ready: heading("AI agent") },
  // #280: fleet health (fixed by #281).
  { issue: 280, route: "_app/fleet.health.tsx", path: "/fleet/health", ready: '[data-testid="fleet-health-sections"]', states: [{ name: "a machine expanded", act: async (page) => {
    const row = page.locator('[data-health-section="machine-table"] button[aria-expanded]').first();
    await row.click();
    await expect(row).toHaveAttribute("aria-expanded", "true");
  } }] },
  // Empty: a member with no installation access sees each list's empty state. Each entry waits for
  // that state's own text, so a recording where the member sees rows fails instead of passing as
  // a second check of the loaded list.
  ...[
    { issue: 273, route: "_app/runner-pools.index.tsx", path: "/runner-pools", empty: "Create your first runner pool" },
    { issue: 274, route: "_app/runners.tsx", path: "/runners", empty: "No managed runners" },
    { issue: 274, route: "_app/queued-jobs.tsx", path: "/queued-jobs", empty: "No queued jobs" },
    { issue: 275, route: "_app/workflow-runs.index.tsx", path: "/workflow-runs", empty: "No workflow runs yet" },
    { issue: 275, route: "_app/live-logs.tsx", path: "/live-logs", empty: "No job logs yet" },
    { issue: 276, route: "_app/agent-runs.tsx", path: "/agent-runs", empty: "No agent runs yet" },
    { issue: 277, route: "_app/repositories.tsx", path: "/repositories", empty: "No repositories yet" },
  ].map(({ empty, ...screen }): Screen => ({ ...screen, ready: `#main :text-is("${empty}"):visible`, role: "member", variant: "empty" })),
  // The root layout: every screen above renders inside it.
  { issue: 270, route: "__root.tsx", path: "/login", ready: heading("Log in to GridOps"), role: "anonymous" },
];

saveRecordingAfterAll();

/** Fails, softly, on each kind of problem the screen has in `state`. */
async function expectReadableOnPhone(page: Page, state: string) {
  const problems = await findMobileProblems(page);
  expect.soft(problems.sideways, `${state}: scrolls sideways`).toEqual([]);
  expect.soft(problems.smallTargets, `${state}: targets under 24 px, too close together`).toEqual([]);
  expect.soft(problems.smallText, `${state}: text under 11 px`).toEqual([]);
  expect.soft(problems.squeezed, `${state}: text squeezed into a sliver`).toEqual([]);
  expect.soft(problems.truncated, `${state}: text cut off`).toEqual([]);
  expect.soft(problems.hoverOnly, `${state}: readable only by hovering`).toEqual([]);
}

for (const theme of THEMES) {
  for (const width of WIDTHS) {
    test.describe(`${width} px, ${theme}`, () => {
      test.use({ viewport: { width, height: 780 }, isMobile: true, hasTouch: true });

      for (const screen of SCREENS) {
        const title = `#${screen.issue} ${screen.route} (${screen.path})${screen.variant ? `, ${screen.variant}` : ""}`;
        (screen.fixme && !RUN_ALL ? test.fixme : test)(title, async ({ page }) => {
          test.setTimeout(60_000);
          await open(page, { path: screen.path, role: screen.role ?? "admin", theme, ready: screen.ready, edit: screen.edit });
          if (screen.lands) expect(new URL(page.url()).pathname).toBe(screen.lands);
          const base = `${screen.route.replace(/[/$.]/g, "_")}${screen.variant ? `-${screen.variant}` : ""}-${width}-${theme}`;
          if (SHOTS) mkdirSync(SHOTS, { recursive: true });
          await expectReadableOnPhone(page, "loaded");
          if (SHOTS) await saveScreens(page, SHOTS, `${base}-loaded`);
          for (const state of screen.states ?? []) {
            await state.act(page);
            await expectReadableOnPhone(page, state.name);
            if (SHOTS) await saveScreens(page, SHOTS, `${base}-${state.name.replace(/\W+/g, "_")}`);
            await (state.close ? state.close(page) : page.keyboard.press("Escape"));
            // Escape closes what the state opened, so the next state starts from the screen.
            await expect(page.locator('[role="dialog"]:visible, [role="alertdialog"]:visible')).toHaveCount(0);
          }
        });
      }
    });
  }
}
