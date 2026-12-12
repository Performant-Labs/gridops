// @vitest-environment jsdom
/**
 * #363 (gridops#352): the fleet health machine detail's "Now" section shows the machine's I/O
 * pressure next to its free disk: `full avg300` (the value the `io-pressure` concern watches) and
 * the busiest disk behind Docker and the runner workspaces, by util. A machine whose agent reports
 * no I/O reads "unknown", never 0 %. The line says "I/O pressure", never a bare "Pressure",
 * which is the admission badge's word (A finding 6).
 */
import { createElement } from "react";
import { describe, expect, it, vi } from "vitest";

import { MachineDetail } from "~/features/fleet-health/machine-detail";
import type { FleetHealth, HostHealth } from "~/features/fleet-health/types";

import { all, fixture, mountEachTest, render } from "./fleet-health-dom";

vi.mock("@tanstack/react-router", async () => {
  const { createElement: element } = await import("react");
  return {
    Link: ({ children, to, ...props }: { children?: unknown; to: string } & Record<string, unknown>) =>
      element("a", { ...props, href: to }, children as never),
  };
});

mountEachTest();

const detail = (host: HostHealth, data: FleetHealth) => createElement(MachineDetail, { data, host, window: "24h" });

/** The fixture and its first machine with a live reading, given `io` (the API's I/O fields). */
function machine(io: Record<string, unknown>) {
  const data = fixture();
  const host = data.hosts.find((candidate) => candidate.live !== null);
  if (!host?.live) throw new Error("the fixture has a machine with a live reading");
  // The fields as the API sends them; assigned, not typed, so this file compiles before and after
  // the schema has them.
  Object.assign(host.live, io);
  return { data, host };
}

const ioLine = () => all('[data-testid="live-io-pressure"]');

describe("the machine detail's I/O pressure (#363)", () => {
  it("shows the five-minute full pressure and the busiest disk with its util", async () => {
    const { data, host } = machine({
      ioPressure: {
        someAvg10BasisPoints: 1234,
        someAvg60BasisPoints: 900,
        someAvg300BasisPoints: 801,
        fullAvg10BasisPoints: 700,
        fullAvg60BasisPoints: 680,
        fullAvg300BasisPoints: 650,
      },
      ioDisks: [
        { device: "sda", awaitMicros: 2_000, utilBasisPoints: 3_000 },
        { device: "nvme0n1", awaitMicros: 13_000, utilBasisPoints: 7_800 },
      ],
    });
    await render(detail(host, data));

    const [line] = ioLine();
    expect(line, "an I/O pressure line in the Now section").toBeDefined();
    expect(line?.closest('[aria-label="Now"]')).not.toBeNull();
    const text = line?.textContent ?? "";
    expect(text).toContain("I/O pressure");
    expect(text).toContain("6.5");
    expect(text).toContain("nvme0n1");
    expect(text).toContain("78");
  });

  it("reads as unknown, not 0 %, for a machine whose agent reports no I/O", async () => {
    const { data, host } = machine({ ioPressure: null, ioDisks: [] });
    await render(detail(host, data));

    const [line] = ioLine();
    expect(line, "an I/O pressure line in the Now section").toBeDefined();
    const text = line?.textContent ?? "";
    expect(text).toContain("I/O pressure");
    expect(text).toContain("unknown");
    expect(text).not.toMatch(/\d\s*%/);
    const now = all('[aria-label="Now"]')[0]?.textContent ?? "";
    expect(now, "never a bare Pressure").not.toMatch(/\bPressure\b/);
  });
});
