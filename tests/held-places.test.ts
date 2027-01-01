// @vitest-environment jsdom
/**
 * #448: the runners that keep a place GitHub gives no answer about, in the console: the count on
 * the pool's page, the mark on the runner's row and in its details, the words in the pool's events,
 * and, with each, the three steps to clear one by hand. The steps are one text, the runbook's.
 * Copy from docs/handoffs/0448-held-places/wireframe.html. The widths are `tests/a11y/held-places.spec.ts`.
 */
import { readFileSync } from "node:fs";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to, params }: { children?: ReactNode; to?: string; params?: Record<string, string> }) =>
    createElement("a", { href: String(to).replace(/\$(\w+)/g, (_, name: string) => params?.[name] ?? `$${name}`) }, children),
  useRouter: () => ({ invalidate: vi.fn() }),
}));

import { TooltipProvider } from "../src/components/ui/tooltip";
import { FleetExecutionSection } from "../src/features/fleet/fleet-profile-section";
import type { Runner } from "../src/features/operations/operations.functions";
import { PoolEventTable } from "../src/features/runner-pools/pool-events";
import type { RunnerPoolEvent } from "../src/features/runner-pools/runner-pools.functions";
import { RunnerRow } from "../src/features/runners/runner-row";
import { formatDateTime } from "../src/lib/utils";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined;
}

class NoopResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

const SINCE = "2027-03-14T16:12:00.000Z";
const MARK = "No answer from GitHub · place held";
const STEPS = [
  "Check that the runner has no job: its output in GridOps, or the repository's Actions page on GitHub. GridOps can't tell.",
  "If the installation is suspended, end the suspension if you want the runner back. Its place counts again at the next answer.",
  "Otherwise use Delete runner in the runner's menu. This works while GitHub fails, and GridOps tries to remove the registration again later. It also stops a job that is running.",
];

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", NoopResizeObserver);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

/** Straight quotes and single spaces, so that only the words are compared. */
const plain = (value: string | null | undefined) => (value ?? "").replaceAll("’", "'").replace(/\s+/g, " ").trim();
const words = (element: Element | null = document.body) => plain(element?.textContent);
const steps = (element: Element = document.body) => [...element.querySelectorAll("ol > li")].map((item) => words(item));
const comesBefore = (first: Element | null, second: Element | null) =>
  Boolean(first && second && first.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING);

/** The innermost element that holds all of `texts`. */
function holding(...texts: string[]) {
  return [...document.body.querySelectorAll("*")].filter((element) => texts.every((text) => words(element).includes(text))).at(-1) ?? null;
}

async function click(element: Element | null | undefined) {
  if (!(element instanceof HTMLElement)) throw new Error("Nothing to click");
  await act(async () => { element.click(); });
}

describe("the steps to clear a runner by hand", () => {
  it("are in the runbook word for word as the console shows them", () => {
    const runbook = readFileSync("docs/per-run-runners.md", "utf8");
    const lists = runbook.split(/\n\s*\n/).filter((block) => /^\s*1\. /.test(block))
      .map((block) => block.trim().split(/\n\s*(?=\d+\. )/).map((item) => plain(item.replace(/^\d+\. /, "").replaceAll("**", ""))));
    expect(lists).toContainEqual(STEPS);
  });
});

describe("the pool's page", () => {
  const MACHINE = "00000001-0000-4000-8000-000000000001";
  const counts = { minCount: 0, desiredCount: 1, maxCount: 4, automatic: true, machines: [{ hostId: MACHINE, name: "machine-1", places: 4 }], runnersWithoutPlace: 0 };
  const LIMIT = "At most 4 runners, set by its machines. Places: machine-1 4.";
  const UNKNOWN = "Whether runners GitHub gives no answer about hold places is unknown right now.";
  const item = {
    enabled: true, placement: "machines", mode: "ephemeral", cpuMillis: 2000, memoryMib: 2048, diskBytes: 0, targetIds: [],
    platforms: [{ id: MACHINE, revision: 1, runtimeKind: "docker", executionOs: "linux", architecture: "x64", image: "runner:fixture", requiresDockerSocket: false }],
  };

  /** Opens Fleet execution of `pool-a` with this capacity answer, and returns the methods of the requests it made. */
  async function open(extra: Record<string, unknown>) {
    const methods: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      if (url.endsWith("/capacity")) return Response.json({ ...counts, ...extra });
      return Response.json(url.endsWith("/queue") ? { items: [], blockedHosts: [] } : { item });
    }));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    await act(async () => root.render(createElement(QueryClientProvider, { client, key: JSON.stringify(extra) },
      createElement(FleetExecutionSection, { dockerImage: "runner:fixture", poolId: "pool-a" }))));
    for (let turn = 0; turn < 20 && !words().includes(LIMIT); turn += 1) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(words(), "the capacity answer is shown").toContain(LIMIT);
    return methods;
  }

  it("says that one place is held, since when, where to look and how to clear it", async () => {
    const methods = await open({ silentRunners: { places: 1, since: Date.parse(SINCE) } });
    const title = "1 place is held by a runner GitHub gives no answer about";
    expect(words()).toContain(title);
    expect(words()).toContain(plain(`Since ${formatDateTime(SINCE)}. The runner keeps its machine's capacity until GitHub answers or the runner is removed.`));
    expect(words()).toContain(MARK);
    expect(words()).toContain("To clear it by hand");
    expect(steps()).toEqual(STEPS);
    const link = [...document.querySelectorAll("a")].find((found) => words(found) === "Show the pool's runners");
    expect(link?.getAttribute("href")).toBe("/runner-pools/pool-a");
    // The runbook's "silent" is a machine without a heartbeat.
    expect(words()).not.toMatch(/silent/i);
    // It only tells: nothing in it stops or removes a runner.
    expect(holding(title, ...STEPS)?.querySelectorAll("button")).toHaveLength(0);
    expect(methods.every((method) => method === "GET")).toBe(true);
  });

  it("says how many places several hold, before the notice about empty places", async () => {
    await open({
      silentRunners: { places: 3, since: Date.parse(SINCE) },
      emptyPlaces: { waitingJobs: 2, machines: [{ hostId: MACHINE, name: "machine-1", places: 1, since: Date.parse(SINCE), cause: "not_ready" }] },
    });
    const title = holding("3 places are held by runners GitHub gives no answer about");
    expect(title).not.toBeNull();
    expect(words()).toContain(plain(`The first since ${formatDateTime(SINCE)}. Each runner keeps its machine's capacity until GitHub answers or the runner is removed.`));
    expect(words()).toContain("To clear one by hand");
    expect(steps()).toEqual(STEPS);
    expect(comesBefore(title, holding("1 place is empty while 2 jobs wait"))).toBe(true);
  });

  it("says that the count is unknown when it couldn't be read, and nothing when there is none or the server doesn't send it", async () => {
    await open({ silentRunners: null });
    expect(words()).toContain(UNKNOWN);
    expect(steps()).toEqual([]);
    for (const nothing of [{ silentRunners: { places: 0, since: null } }, {}]) {
      await open(nothing);
      expect(words(), JSON.stringify(nothing)).not.toContain("GitHub gives no answer");
      expect(steps(), JSON.stringify(nothing)).toEqual([]);
    }
  });
});

describe("the runner's row", () => {
  const ordinary: Runner = {
    id: "r-1", name: "pool-a-1", provider: "docker", platform: "github", status: "idle", busy: false, ephemeral: true, os: "linux",
    architecture: "x64", containerId: null, githubRunnerId: null, bitbucketRunnerUuid: null, failureReason: null, registeredAt: null,
    lastHeartbeatAt: null, createdAt: "2027-03-14T12:00:00.000Z", poolId: "pool-a", poolName: "pool-a", poolPaused: false,
    accountLogin: "acme", repository: "acme/web", currentJobName: null, currentRunId: null, canManage: true,
    machine: { id: "00000001-0000-4000-8000-000000000001", name: "machine-1", runtime: "docker", os: "linux", architecture: "x64" },
  };
  const marked = (extra: Partial<Runner> = {}) => ({ ...ordinary, unansweredPlaceHeld: true, unansweredSince: SINCE, ...extra }) as Runner;
  const CANNOT_MANAGE = "You can't manage this runner. Ask someone who can to delete it.";

  /** Shows the runner's row, and opens its details. */
  async function details(runner: Runner) {
    await act(async () => root.render(createElement(TooltipProvider, { key: JSON.stringify(runner) } as never, createElement(RunnerRow, { runner }))));
    await click(document.querySelector(`button[aria-label="Show details for ${runner.name}"]`));
    const panel = document.querySelector('[role="dialog"]');
    if (!panel) throw new Error("No details panel");
    return panel;
  }

  it("marks a runner whose place is held, and its details say since when, where and how to clear it", async () => {
    const panel = await details(marked());
    expect(words(container)).toContain(MARK);
    expect(words(panel)).toContain("GitHub gives no answer about this runner");
    expect(words(panel)).toContain(plain(`Since ${new Date(SINCE).toLocaleString()}. Its place is held: it keeps its capacity on machine-1 until GitHub answers or the runner is removed.`));
    expect(steps(panel)).toEqual(STEPS);
    // The list's values are cut to one line, so the steps are not among them.
    expect(comesBefore(panel.querySelector("ol"), panel.querySelector("dl"))).toBe(true);
    expect(words(panel)).not.toContain(CANNOT_MANAGE);
    expect(words()).not.toMatch(/silent/i);
  });

  it("tells a viewer who can't manage the runner to ask someone who can, and names no machine it doesn't know", async () => {
    const panel = await details(marked({ canManage: false, machine: { ...ordinary.machine!, name: null } }));
    expect(words(panel)).toContain("it keeps its capacity on its machine until");
    expect(words(panel)).toContain(CANNOT_MANAGE);
  });

  it("marks only the runner the server marks, not the one beside it nor an older server's", async () => {
    const others = [ordinary, { ...ordinary, unansweredPlaceHeld: false, unansweredSince: null }].map((runner, index) => ({ ...runner, id: `o-${index}`, name: `ordinary-${index}` }) as Runner);
    await act(async () => root.render(createElement(TooltipProvider, null,
      ...[marked(), ...others].map((runner) => createElement("section", { key: runner.id }, createElement(RunnerRow, { runner }))))));
    expect([...container.querySelectorAll("section")].map((row) => words(row).includes(MARK))).toEqual([true, false, false]);
    for (const runner of others) {
      const panel = await details(runner);
      expect(words(panel)).not.toContain("GitHub gives no answer");
      expect(steps(panel)).toEqual([]);
    }
  });
});

describe("the pool's events", () => {
  const event = (id: string, name: string, level: RunnerPoolEvent["level"]): RunnerPoolEvent => ({
    id, event: name, level, runnerId: "r-1", message: `The reconciler's own words (${id}).`, metadata: '{"lastError":"It broke"}', createdAt: SINCE,
  });
  const LINE = "From then on the runner keeps its place until GitHub answers or the runner is removed.";
  const HOW = "How to clear it by hand";

  const show = (...events: RunnerPoolEvent[]) => act(async () => root.render(createElement(TooltipProvider, null, createElement(PoolEventTable, { events }))));
  /** The line of an event, with what belongs to it. */
  const groups = () => [...container.querySelectorAll('[role="rowgroup"]')];
  const title = (group: Element | undefined) => words(group?.querySelector('[role="cell"]') ?? null);

  it("say in words that GitHub gives no answer and that it answers again; only the first says that the place is held", async () => {
    await show(event("limit", "runner.github_unanswered_limit", "warning"), event("answered", "runner.github_answered", "info"), event("other", "pool_scaled", "info"));
    const [limit, answered, other] = groups();
    expect([limit, answered, other].map(title)).toEqual(["GitHub gives no answer", "GitHub answers again", "pool scaled"]);
    expect([limit, answered, other].map((group) => words(group).includes(LINE))).toEqual([true, false, false]);
    expect([limit, answered, other].map((group) => words(group).includes(HOW))).toEqual([true, false, false]);
    // The reconciler's message stays as it is.
    expect(words(limit)).toContain("The reconciler's own words (limit).");
  });

  it("open the steps from the event, without opening the event's own details", async () => {
    await show(event("limit", "runner.github_unanswered_limit", "warning"));
    const how = [...document.querySelectorAll("button")].find((button) => words(button) === HOW);
    expect(how, `a "${HOW}" button`).toBeDefined();
    await click(how);
    const dialog = document.querySelector('[role="dialog"]');
    expect(words(dialog)).toContain("Clear a runner by hand");
    expect(steps(dialog ?? undefined)).toEqual(STEPS);
    // A click in the dialog reaches the row through React, though not through the page.
    await click(dialog?.querySelector("li"));
    expect(container.querySelector('[role="row"][aria-expanded]')?.getAttribute("aria-expanded")).toBe("false");
    expect(words(container)).not.toContain("It broke");
  });
});
