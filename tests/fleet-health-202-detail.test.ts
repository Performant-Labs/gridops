// @vitest-environment jsdom
/**
 * #202's own tests for what the contract leaves open: the "Now" readings in an expanded detail,
 * the per-category numbers against the fixture, the slowest job keys, the speed-index lines and
 * the machine-detail slot's state.
 *
 * No `vi.mock` of the router here (#241): the slot and in-page link tests render the whole page
 * under a real router (`./fleet-health-router`), and nothing else this file renders imports it.
 */
import { createElement } from "react";
import { describe, expect, it } from "vitest";

import { slowestKeys, usagePoints } from "~/features/fleet-health/machine-detail-window";
import { MachineScoreTable } from "~/features/fleet-health/machine-score-table";
import type { FleetHealth } from "~/features/fleet-health/types";

import { all, button, click, fixture, one, render, mountEachTest, settle } from "./fleet-health-dom";
import { renderHealthPageAt, resetLocationEachTest } from "./fleet-health-router";

mountEachTest();
resetLocationEachTest();

const table = (data: FleetHealth) => createElement(MachineScoreTable, { data, window: "24h" });
const toggle = (hostId: string) => one<HTMLButtonElement>("button[aria-expanded]", one(`#machine-${hostId}`));
const hostByName = (data: FleetHealth, name: string) => {
  const host = data.hosts.find((candidate) => candidate.name === name);
  if (!host) throw new Error(`the fixture has a machine named ${name}`);
  return host;
};

/** Renders the table, expands the machine and returns its detail element. */
async function openDetail(data: FleetHealth, hostId: string) {
  await render(table(data));
  await click(toggle(hostId));
  return one(`[data-machine-detail="${hostId}"]`);
}

describe("machine summary rows", () => {
  it("labels each machine's band and live status", async () => {
    const data = fixture();
    await render(table(data));
    expect(one(`#machine-${hostByName(data, "host-i").id}`).textContent).toContain("Good");
    expect(one(`#machine-${hostByName(data, "Host-J").id}`).textContent).toContain("Poor");
    expect(one(`#machine-${hostByName(data, "host-c").id}`).textContent).toContain("Fair");
    expect(one(`#machine-${hostByName(data, "MacBookPro").id}`).textContent).toContain("No score");
    expect(one(`#machine-${hostByName(data, "host-i").id}`).textContent).toContain("Online");
    expect(one(`#machine-${hostByName(data, "host-e").id}`).textContent).toContain("Offline");
  });

  it("writes one speed-index line per runner size", async () => {
    const data = fixture();
    const hostI = hostByName(data, "host-i");
    await render(table(data));
    expect(one('[data-speed-cpu="1500"]', one(`#machine-${hostI.id}`)).textContent).toContain("Not enough data at 1.5 CPU");
    expect(one('[data-speed-cpu="2000"]', one(`#machine-${hostI.id}`)).textContent).toContain("1.01× fleet median at 2 CPU");
    expect(one('[data-speed-cpu="2000"]', one(`#machine-${hostByName(data, "host-c").id}`)).textContent).toContain("1.42× fleet median at 2 CPU");
  });
});

describe("machine detail — now", () => {
  it("shows CPU and memory reserved and used against the budget, and disk free", async () => {
    const data = fixture();
    const detail = await openDetail(data, hostByName(data, "host-i").id);
    expect(detail.textContent).toContain("9 cores reserved · 7.4 cores used of 22.8 cores");
    expect(detail.textContent).toContain("18 GB reserved · 20.5 GB used of 64 GB");
    expect(detail.textContent).toContain("Disk free: 300 GB of 500 GB");
  });

  it("reports start failures and the runners running by category", async () => {
    const data = fixture();
    const detail = await openDetail(data, hostByName(data, "host-i").id);
    expect(detail.textContent).toContain("No start failures in the last hour.");
    expect(detail.textContent).toContain("Fix agent · 1");
    const hostJ = await openDetail(data, hostByName(data, "Host-J").id);
    expect(hostJ.textContent).toContain("3 start failures in the last hour.");
  });
});

describe("machine detail — in the window", () => {
  it("matches the per-category table to the fixture", async () => {
    const data = fixture();
    const detail = await openDetail(data, hostByName(data, "host-i").id);
    const rows = all("[data-category]", detail);
    expect(rows.map((row) => row.getAttribute("data-category"))).toEqual(["test", "build", "check", "other"]);
    const [test, build] = rows;
    expect(test?.textContent).toContain("150");
    expect(test?.textContent).toContain("5 min");
    expect(test?.textContent).toContain("13 min 20 s");
    expect(build?.textContent).toContain("60");
    expect(build?.textContent).toContain("6 min 15 s");
  });

  it("caps the slowest job keys at five, the ones pushing the index up most first", () => {
    const data = fixture();
    const hostC = slowestKeys(hostByName(data, "host-c"));
    expect(hostC.map((entry) => entry.key)).toEqual(["acme/app / CI / e2e", "acme/app / CI / build", "acme/app / CI / unit"]);
    expect(hostC[0]).toMatchObject({ cpuMillis: 2000, hostMedianMs: 870000, fleetMedianMs: 600000, hostRuns: 14, fleetRuns: 98 });
    const hostI = slowestKeys(hostByName(data, "host-i"));
    expect(hostI).toHaveLength(4);
    expect(hostI[0]).toMatchObject({ key: "acme/app / CI / lint", cpuMillis: 1500 });
  });

  it("maps the hourly usage onto one point per hour per category", () => {
    const data = fixture();
    const hostI = usagePoints(hostByName(data, "host-i"));
    expect(hostI.categories).toEqual(["test", "build", "check", "other"]);
    expect(hostI.points).toHaveLength(24);
    expect(hostI.points[0]).toEqual({ build: 0.63, check: 0.52, hour: 1795129200000, other: 0.84, test: 1.57 });
    const macBook = usagePoints(hostByName(data, "MacBookPro"));
    expect(macBook.categories).toEqual([]);
    expect(macBook.points).toHaveLength(24);
    expect(macBook.points[0]).toEqual({ hour: 1795129200000 });
  });

  it("tells a machine with no data what is missing", async () => {
    const data = fixture();
    const detail = await openDetail(data, hostByName(data, "MacBookPro").id);
    expect(detail.textContent).toContain("No CPU-hours recorded in the window.");
    expect(detail.textContent).toContain("No jobs completed on this machine in the window.");
    expect(detail.textContent).toContain("Not enough data: fewer than 3 job keys qualify.");
  });
});

describe("machine detail slot", () => {
  const PROMPT = "Expand a machine above to see what it is doing now and what it ran in the window.";
  const slot = () => one('[data-health-section="machine-detail"]');

  // #241 item 6: the slot names the machine expanded in the table, and prompts when none is.
  it("explains itself when no machine is expanded, and names the machine once one is", async () => {
    const data = fixture();
    const hostC = hostByName(data, "host-c");
    await renderHealthPageAt("/fleet/health", data);
    expect(slot().textContent).toContain(PROMPT);

    await click(toggle(hostC.id));
    expect(slot().textContent).toContain(hostC.name);
    expect(slot().textContent).not.toContain(PROMPT);
    // The full detail stays in the row: the slot names the machine, it does not repeat it.
    expect(all("[data-machine-detail]").map((detail) => detail.getAttribute("data-machine-detail"))).toEqual([hostC.id]);

    await click(toggle(hostC.id));
    expect(slot().textContent).toContain(PROMPT);
    expect(slot().textContent).not.toContain(hostC.name);
  });
});

describe("deep links", () => {
  it("survives a malformed machine hash", async () => {
    window.location.hash = "#machine-%E0%A4";
    const data = fixture();
    await render(table(data));
    expect(all("[data-machine-detail]")).toHaveLength(0);
    expect(all('[id^="machine-"]')).toHaveLength(data.hosts.length);
  });

  // #241 item 2: a concern link on the page itself is a same-route navigation, which re-renders
  // nothing that reads `window.location`. Click the real `Link` under a real router and render
  // nothing again: a second `render()` or a `router.navigate` would hide the bug.
  it("opens the machine when an in-page concern link is clicked", async () => {
    const data = fixture();
    const hostC = hostByName(data, "host-c");
    await renderHealthPageAt("/fleet/health", data);
    expect(toggle(hostC.id).getAttribute("aria-expanded")).toBe("false");

    // The fixture's in-page machine links are past the first five concerns.
    await click(button(`Show all ${data.concerns.length}`));
    await click(one(`a[href="/fleet/health#machine-${hostC.id}"]`));
    await settle();

    expect(window.location.hash, "the navigation happened").toBe(`#machine-${hostC.id}`);
    expect(toggle(hostC.id).getAttribute("aria-expanded")).toBe("true");
    expect(all("[data-machine-detail]").map((detail) => detail.getAttribute("data-machine-detail"))).toEqual([hostC.id]);
  });
});
