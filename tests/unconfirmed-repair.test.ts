import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { repairResultSchema, unconfirmedListSchema, type UnconfirmedPlacement } from "../src/features/fleet/admin-contracts";
import { asksForRepairs, repairEffect, repairIsDestructive, repairQuestion, sinceLabel } from "../src/features/fleet/unconfirmed-repair";

const placement = (repair: UnconfirmedPlacement["repair"], id = "00000000-0000-4000-8000-000000000001") => ({
  placementId: id,
  runnerId: "runner-1",
  runnerName: "pool-1",
  poolId: "pool",
  poolName: "Pool",
  since: 1_800_000_000_000,
  command: null,
  repair,
});

describe("the repair of a running placement lost with its machine (#422)", () => {
  it("parses a listed placement with the new repair, and nothing else new", () => {
    const parsed = unconfirmedListSchema.parse({ items: [placement("release_lost")] });
    expect(parsed.items[0]!.repair).toBe("release_lost");
    expect(() => unconfirmedListSchema.parse({ items: [placement("release_lost" as never)] })).not.toThrow();
    expect(() => unconfirmedListSchema.parse({ items: [placement("forget" as never)] })).toThrow();
    expect(() => unconfirmedListSchema.parse({ items: [{ ...placement("release_lost"), machine: "silent" }] })).toThrow();
    expect(repairResultSchema.parse({ repaired: ["00000000-0000-4000-8000-000000000001"] }).repaired).toHaveLength(1);
  });

  it("still parses the two repairs it had", () => {
    expect(unconfirmedListSchema.parse({ items: [placement("reinspect"), placement("release", "00000000-0000-4000-8000-000000000002")] }).items).toHaveLength(2);
  });

  it("asks the server for repairs when only running placements exist, so the panel can be reached", () => {
    expect(asksForRepairs({ uncertainPlacementCount: 0, runningCiPlacementCount: 1, runningFixPlacementCount: 0 })).toBe(true);
    expect(asksForRepairs({ uncertainPlacementCount: 0, runningCiPlacementCount: 0, runningFixPlacementCount: 2 })).toBe(true);
    expect(asksForRepairs({ uncertainPlacementCount: 1, runningCiPlacementCount: 0, runningFixPlacementCount: 0 })).toBe(true);
    expect(asksForRepairs({ uncertainPlacementCount: 0, runningCiPlacementCount: 0, runningFixPlacementCount: 0 })).toBe(false);
  });

  it("is what the machine page's panel asks, and the panel hides when nothing is listed and nothing blocks", () => {
    const page = readFileSync(new URL("../src/routes/_app/fleet.machines.$hostId.tsx", import.meta.url), "utf8");
    expect(page).toContain("asksForRepairs(host.counts)");
    expect(page).not.toContain("host.counts.uncertainPlacementCount > 0 ? <UnconfirmedSection");
    expect(page).toContain("if (!blocked && items.length === 0) return null;");
  });

  it("tells the administrator the runner may still be running and must be stopped there", () => {
    expect(repairEffect.release_lost).toMatch(/went silent or was recovered/);
    expect(repairEffect.release_lost).toMatch(/stop it there/);
    expect(repairQuestion([placement("release_lost")])).toBe(`Repair this job? ${repairEffect.release_lost}`);
  });

  it("asks once for a batch and counts each kind", () => {
    const question = repairQuestion([placement("release_lost", "a"), placement("release_lost", "b"), placement("release", "c"), placement("reinspect", "d")]);
    expect(question).toContain("Repair 4 jobs?");
    expect(question).toContain("1 never confirmed starting");
    expect(question).toContain("2 were running when their machine went silent or was recovered");
    expect(question).toContain("1 confirmed running");
  });

  it("keeps today's question for the two repairs it already had", () => {
    expect(repairQuestion([placement("release", "a"), placement("reinspect", "b")])).toBe(
      "Repair 2 jobs? 1 never confirmed starting: their capacity is freed and they’re marked failed, so stop any of their runners still on the machine. 1 confirmed running: GridOps checks them and removes them when done.",
    );
  });

  it("is the red button for every repair that frees a runner, not for the one that re-inspects it", () => {
    expect(repairIsDestructive([placement("release_lost")])).toBe(true);
    expect(repairIsDestructive([placement("release")])).toBe(true);
    expect(repairIsDestructive([placement("reinspect")])).toBe(false);
  });

  it("says when a lost placement last changed, not that it became unconfirmed", () => {
    expect(sinceLabel("release_lost")).toBe("Last changed");
    expect(sinceLabel("release")).toBe("Became unconfirmed");
  });
});
