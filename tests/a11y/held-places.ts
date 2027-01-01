/** Made-up answers with a runner that keeps a place GitHub gives no answer about (#448). */
import type { EditAnswer } from "./api";

const POOL_ID = "0f000004-0000-4000-8000-000000000001";
const SINCE = "2026-11-26T17:12:00.000Z";

export const HELD_POOL_PATH = `/runner-pools/${POOL_ID}`;
/** 21 characters: about the longest name the marked row makes room for, so a narrower row shows. */
export const HELD_RUNNER = "linux-docker-7f3c9b02";
export const HELD_MARK = "No answer from GitHub · place held";
export const HELD_REPOSITORY = "acme/held-by-hand";

/** The first runner of each list (all, and the pool's own) is marked; the pool's count, and its events, say so too. */
export const heldPlaces: EditAnswer = (path, body) => {
  const pathname = path.split("?")[0];
  if (pathname === "/api/v1/runners") {
    const list = body as { items: Array<Record<string, unknown>> };
    const runner = list.items[0];
    if (runner) Object.assign(runner, {
      name: HELD_RUNNER, platform: "github", status: "idle", busy: false, currentJobName: null, currentRunId: null, repository: HELD_REPOSITORY,
      machine: { id: "0f000001-0000-4000-8000-000000000001", name: "machine-1", runtime: "docker", os: "linux", architecture: "x64" },
      unansweredPlaceHeld: true, unansweredSince: SINCE,
    });
    return list;
  }
  if (pathname === `/api/v1/fleet/pools/${POOL_ID}/capacity`) {
    return {
      minCount: 0, desiredCount: 1, maxCount: 4, automatic: true, runnersWithoutPlace: 0, emptyPlaces: { waitingJobs: 0, machines: [] },
      machines: [{ hostId: "0f000001-0000-4000-8000-000000000001", name: "machine-1", places: 4 }],
      silentRunners: { places: 1, since: Date.parse(SINCE) },
    };
  }
  if (pathname === `/api/v1/runner-pools/${POOL_ID}/events`) {
    const event = (id: string, level: string, name: string, message: string, createdAt: string) => ({ id, level, event: name, message, metadata: "{}", runnerId: "0a000004-0000-4000-8000-0100000ea605", createdAt });
    const items = [
      event("held-2", "info", "runner.github_answered", "GitHub answers again about runner pool-a-52d0. Its place counts as before.", "2026-11-26T20:10:00.000Z"),
      event("held-1", "warning", "runner.github_unanswered_limit", `GitHub has given no answer about runner ${HELD_RUNNER} for 10 minutes. Last error: It broke.`, SINCE),
    ];
    return { ...(body as object), items, total: items.length };
  }
  return body;
};
