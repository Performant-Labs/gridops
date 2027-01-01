// @vitest-environment jsdom
/** Pool settings → Fleet execution: why the pool's queued runners wait for a machine. */
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { FleetExecutionSection } from "../src/features/fleet/fleet-profile-section";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children?: unknown; to?: string }) => createElement("a", { href: String(to) }, children as never),
}));

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined;
}

class NoopResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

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

it("says that a machine is kept for a larger request, and not that no machine can take the runner", async () => {
  const item = {
    enabled: true, placement: "machines", mode: "ephemeral", cpuMillis: 1000, memoryMib: 1024, diskBytes: 0, targetIds: [],
    platforms: [{
      id: "00000001-0000-4000-8000-000000000001", revision: 1, runtimeKind: "docker", executionOs: "linux", architecture: "x64",
      image: "runner:fixture", requiresDockerSocket: false,
    }],
  };
  const waiting = { runnerId: "runner-1", runnerName: null, reason: "machine_held_for_a_larger_request", queuedAt: 1 };
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (url.endsWith("/queue")) return Response.json({ items: [waiting], blockedHosts: [] });
    return url.endsWith("/profile") ? Response.json({ item }) : Response.json({}, { status: 404 });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => root.render(createElement(QueryClientProvider, { client },
    createElement(FleetExecutionSection, { dockerImage: "runner:fixture", poolId: "pool-1" }))));
  for (let index = 0; index < 5; index += 1) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });

  const text = document.body.textContent ?? "";
  expect(text).toContain("1 runner is waiting for a machine");
  expect(text).not.toContain("No machine can take it yet.");
  expect(text).toMatch(/larger (request|runner|job)/);
});
