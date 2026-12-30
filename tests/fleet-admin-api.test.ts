/** Verifies fleet administration paths, bodies and response parsing. */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  deleteHost, getPoolCapacity, getPoolProfile, listHostGrants, listTargets, savePoolProfile, setBackendEnabled, setHostGrant, setHostLifecycle,
} from "../src/features/fleet/admin-api";
import type { ProfileInput } from "../src/features/fleet/admin-contracts";
import { emptyPlacesNotice, runnerLimitText } from "../src/features/fleet/runner-limit";

const hostId = "00000001-0000-4000-8000-000000000001";
const backendId = "00000002-0000-4000-8000-000000000001";
const targetId = "00000008-0000-4000-8000-000000000001";
const profileInput: ProfileInput = {
  enabled: true, placement: "machines", mode: "ephemeral", cpuMillis: 2000, memoryMib: 2048, diskBytes: 0,
  platforms: [{ runtimeKind: "docker", executionOs: "linux", architecture: "arm64", image: "ghcr.io/actions/actions-runner:latest", requiresDockerSocket: false }],
};

const calls = (fetcher: ReturnType<typeof vi.fn>) => fetcher.mock.calls as Array<[string, RequestInit]>;

afterEach(() => vi.unstubAllGlobals());

describe("a pool's limit", () => {
  const read = async (body: unknown) => {
    const fetcher = vi.fn().mockResolvedValue(Response.json(body));
    vi.stubGlobal("fetch", fetcher);
    const text = runnerLimitText(await getPoolCapacity("pool-1"));
    expect(calls(fetcher)[0]?.[0]).toBe("/api/v1/fleet/pools/pool-1/capacity");
    return text;
  };

  it("says who sets it and what places each machine has", async () => {
    const counts = { minCount: 0, desiredCount: 1 };
    const machines = [{ hostId, name: "one", places: 10 }, { hostId: backendId, name: "two", places: 10 }];
    expect(await read({ ...counts, maxCount: 20, automatic: true, machines })).toBe("At most 20 runners, set by its machines. Places: one 10, two 10.");
    expect(await read({ ...counts, maxCount: 16, automatic: false, machines })).toBe("At most 16 runners, a fixed limit. Places: one 10, two 10.");
    expect(await read({ ...counts, maxCount: 1, automatic: true, machines: [] })).toBe("At most 1 runner, set by its machines. No active machine has places for it.");
    expect(await read({ ...counts, maxCount: 21, automatic: true, machines, runnersWithoutPlace: 1 })).toBe("At most 21 runners, set by its machines. Places: one 10, two 10. The maximum includes 1 runner beyond these places, such as on a machine that is draining.");
    expect(await read({ ...counts, maxCount: 7, machines, runnersWithoutPlace: 2 })).toBe("At most 7 runners, a fixed limit. Places: one 10, two 10. The pool has 2 runners beyond these places, such as on a machine that is draining.");
  });

  it("names the machines whose places stand empty while jobs wait", async () => {
    const machine = { hostId, name: "one", places: 4, since: 1000, cause: "limit_too_low" };
    const notice = (emptyPlaces: Parameters<typeof emptyPlacesNotice>[0]) => emptyPlacesNotice(emptyPlaces, (at) => `t${at}`);
    expect(notice({ waitingJobs: 11, machines: [machine, { ...machine, name: "two", places: 1, cause: "new_one" }] })).toEqual({
      tone: "warning",
      title: "5 places are empty while 11 jobs wait",
      lines: ["one: 4 empty since t1000, the pool’s maximum is too low.", "two: 1 empty since t1000, for a reason this page doesn’t know."],
    });
    expect(notice({ waitingJobs: 3, machines: [{ ...machine, cause: "not_active" }] })?.tone).toBe("info");
    expect(notice({ waitingJobs: 3, machines: [] })).toBeNull();
    expect(notice(null)).toBeNull();
    const counts = { minCount: 0, desiredCount: 1, maxCount: 1 };
    vi.stubGlobal("fetch", vi.fn().mockImplementation(() => Promise.resolve(Response.json({ ...counts, emptyPlaces: null }))));
    expect((await getPoolCapacity("pool-1")).emptyPlaces).toBeNull();
  });
});

describe("fleet admin browser transport", () => {
  it("sends empty-response mutations as same-origin JSON without retrying", async () => {
    const fetcher = vi.fn().mockImplementation(() => Promise.resolve(new Response(null, { status: 200 })));
    vi.stubGlobal("fetch", fetcher);
    await expect(setHostLifecycle(hostId, 4, "draining")).resolves.toBeUndefined();
    await expect(setBackendEnabled(hostId, backendId, true)).resolves.toBeUndefined();
    await expect(setHostGrant(hostId, targetId, { allowSchedule: true, allowNative: false, allowDockerSocket: false })).resolves.toBeUndefined();

    const [lifecycle, enabled, grant] = calls(fetcher);
    expect(lifecycle?.[0]).toBe(`/api/v1/fleet/hosts/${hostId}/lifecycle`);
    expect(JSON.parse(String(lifecycle?.[1].body))).toEqual({ expectedRevision: 4, lifecycle: "draining" });
    expect(enabled?.[0]).toBe(`/api/v1/fleet/hosts/${hostId}/backends/${backendId}/enabled`);
    expect(JSON.parse(String(enabled?.[1].body))).toEqual({ enabled: true });
    expect(grant?.[0]).toBe(`/api/v1/fleet/hosts/${hostId}/grants/${targetId}`);
    for (const [, init] of calls(fetcher)) {
      expect(init).toMatchObject({ method: "POST", credentials: "same-origin", cache: "no-store", redirect: "error" });
      expect(new Headers(init.headers).get("Content-Type")).toBe("application/json");
    }

    expect(() => setHostLifecycle(hostId, 0, "active")).toThrow();
    expect(() => setHostLifecycle(hostId, 1, "retired" as never)).toThrow();
    expect(() => setBackendEnabled("../secrets", backendId, true)).toThrow();
    expect(fetcher).toHaveBeenCalledTimes(3);

    fetcher.mockResolvedValue(Response.json({ code: "revision_conflict", message: "Fleet revision has changed",
      requestId: hostId, details: null }, { status: 409 }));
    await expect(setHostLifecycle(hostId, 4, "active")).rejects.toMatchObject({ status: 409, code: "revision_conflict" });
    expect(fetcher).toHaveBeenCalledTimes(4);
  });

  it("reads targets, grants and pool profiles and saves a profile with PUT", async () => {
    const profile = { ...profileInput, platforms: profileInput.platforms.map((platform) => ({ ...platform, id: targetId, revision: 2 })), targetIds: [targetId], hostIds: [hostId], exclusiveLabels: true, inMemoryTmp: true, inMemoryTmpMib: 2048, firstOnSharedMachines: true };
    const fetcher = vi.fn()
      .mockResolvedValueOnce(Response.json({ items: [{ id: targetId, kind: "github_repository", label: "acme/api" }] }))
      .mockResolvedValueOnce(Response.json({ items: [{ targetId, label: "acme/api", allowSchedule: true, allowNative: false, allowDockerSocket: false }] }))
      .mockResolvedValueOnce(Response.json({ item: null }))
      .mockResolvedValueOnce(Response.json({ item: profile }))
      .mockResolvedValueOnce(Response.json({ item: { ...profile, secret: "x" } }));
    vi.stubGlobal("fetch", fetcher);

    await expect(listTargets()).resolves.toEqual({ items: [{ id: targetId, kind: "github_repository", label: "acme/api" }] });
    await expect(listHostGrants(hostId)).resolves.toMatchObject({ items: [{ targetId, allowSchedule: true }] });
    await expect(getPoolProfile("fleet-pool")).resolves.toEqual({ item: null });
    await expect(savePoolProfile("fleet-pool", profileInput)).resolves.toEqual({ item: profile });
    await expect(getPoolProfile("fleet-pool")).rejects.toMatchObject({ code: "invalid_response" });

    // A server from before pinning (#131) sends no hostIds: the profile reads as unpinned. Nor does one from
    // before them send exclusiveLabels (#134), inMemoryTmp (#394) or firstOnSharedMachines (#461), which read as off.
    // One from before the size of /tmp (#502) keeps 1024 MiB.
    const { hostIds: _pins, exclusiveLabels: _exclusive, inMemoryTmp: _tmp, inMemoryTmpMib: _size, firstOnSharedMachines: _first, ...unpinned } = profile;
    fetcher.mockResolvedValueOnce(Response.json({ item: unpinned }));
    await expect(getPoolProfile("fleet-pool")).resolves.toEqual({ item: { ...unpinned, hostIds: [], exclusiveLabels: false, inMemoryTmp: false, inMemoryTmpMib: 1024, firstOnSharedMachines: false } });

    const sent = calls(fetcher);
    expect(sent.map(([path]) => path)).toEqual([
      "/api/v1/fleet/targets",
      `/api/v1/fleet/hosts/${hostId}/grants`,
      "/api/v1/fleet/pools/fleet-pool/profile",
      "/api/v1/fleet/pools/fleet-pool/profile",
      "/api/v1/fleet/pools/fleet-pool/profile",
      "/api/v1/fleet/pools/fleet-pool/profile",
    ]);
    expect(sent[3]?.[1]).toMatchObject({ method: "PUT" });
    expect(JSON.parse(String(sent[3]?.[1].body))).toEqual(profileInput);
    expect(() => savePoolProfile("fleet-pool", { ...profileInput, cpuMillis: 0 })).toThrow();
    expect(() => getPoolProfile("../pools")).toThrow();
  });

  it("deletes a machine with DELETE and surfaces every refusal reason", async () => {
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json({ hostId }));
    vi.stubGlobal("fetch", fetcher);
    await expect(deleteHost(hostId)).resolves.toEqual({ hostId });
    const [path, init] = calls(fetcher)[0] ?? ["", {}];
    expect(path).toBe(`/api/v1/fleet/hosts/${hostId}`);
    expect(init).toMatchObject({ method: "DELETE", credentials: "same-origin", cache: "no-store", redirect: "error" });
    expect(init.body).toBeUndefined();
    expect(() => deleteHost("../secrets")).toThrow();

    fetcher.mockResolvedValue(Response.json({
      code: "host_not_deletable", message: "Machine cannot be deleted yet", requestId: hostId,
      details: { kind: "delete_blocked", reasons: ["live_placement", "pending_command"] },
    }, { status: 409 }));
    await expect(deleteHost(hostId)).rejects.toMatchObject({
      status: 409, code: "host_not_deletable", details: { kind: "delete_blocked", reasons: ["live_placement", "pending_command"] },
    });
    expect(fetcher).toHaveBeenCalledTimes(2);
  });
});
