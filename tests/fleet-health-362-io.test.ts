// @vitest-environment jsdom
/**
 * #362 (gridops#352): a loaded machine shows its I/O pressure in fleet health.
 *
 * `hosts[].live.io` is the newest root sample's I/O (`crates/gridops-api/tests/fleet_http/io_pressure.rs`):
 * `{ pressure: { some: { avg10, avg60, avg300 }, full: {…} } | null, disks: [{ device, awaitMicros, utilHundredths }] } | null`,
 * the averages and the utilisation in hundredths of a percent and the await in microseconds. The machine's
 * "Now" detail shows the pressure (`full avg300` at least) and each disk's await and utilisation.
 */
import { createElement } from "react";
import { describe, expect, it } from "vitest";

import fixtureJson from "../src/features/fleet-health/fixture.json";
import { MachineScoreTable } from "~/features/fleet-health/machine-score-table";
import { fleetHealthSchema } from "~/features/fleet-health/types";

import { click, one, render, mountEachTest } from "./fleet-health-dom";

mountEachTest();

/** #352's loaded host: `full avg300` 6.5%, its NVMe disk 79% busy at 13.4 ms, and an idle disk. */
const LOADED_IO = {
  pressure: {
    some: { avg10: 2310, avg60: 1875, avg300: 1420 },
    full: { avg10: 812, avg60: 701, avg300: 650 },
  },
  disks: [
    { device: "nvme0n1", awaitMicros: 13400, utilHundredths: 7900 },
    { device: "sda", awaitMicros: null, utilHundredths: 0 },
  ],
};

/** The fixture with `io` on every machine's live reading: the loaded one on `name`, none on the rest. */
function fixtureWithIo(name: string) {
  const raw = structuredClone(fixtureJson) as { hosts: { name: string; live: Record<string, unknown> | null }[] };
  for (const host of raw.hosts) {
    if (host.live) host.live.io = host.name === name ? structuredClone(LOADED_IO) : null;
  }
  return fleetHealthSchema.parse(raw);
}

describe("machine detail — I/O now", () => {
  it("shows the loaded machine's I/O pressure and each disk's await and utilisation", async () => {
    const data = fixtureWithIo("host-i");
    const hostI = data.hosts.find((host) => host.name === "host-i");
    if (!hostI) throw new Error("the fixture has host-i");
    await render(createElement(MachineScoreTable, { data, window: "24h" }));
    await click(one<HTMLButtonElement>("button[aria-expanded]", one(`#machine-${hostI.id}`)));
    const now = one('section[aria-label="Now"]', one(`[data-machine-detail="${hostI.id}"]`));
    const text = now.textContent ?? "";
    expect(text).toMatch(/I\/O pressure/);
    expect(text).toMatch(/6\.50?\s?%/);
    expect(text).toContain("nvme0n1");
    expect(text).toMatch(/13\.40?\s?ms/);
    expect(text).toMatch(/79(\.0+)?\s?%/);
    expect(text).toContain("sda");
  });
});
