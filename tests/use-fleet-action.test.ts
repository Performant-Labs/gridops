// @vitest-environment jsdom
/**
 * #397: `useFleetAction` moved out of the machine page into `src/features/fleet/use-fleet-action.ts`
 * and gained a result-dependent form of its `success` argument. Every machine action on the page
 * still passes a plain string, so that form must keep behaving exactly as before: one success toast,
 * one error toast on a failure, and a refresh of every fleet view either way. The result form is
 * pinned through the lift component (`tests/start-gate-lift.test.ts`).
 */
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { useFleetAction } from "../src/features/fleet/use-fleet-action";

const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), message: vi.fn(), warning: vi.fn() }));
vi.mock("sonner", () => ({ toast }));

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined;
}

type Action = ReturnType<typeof useFleetAction>;

let container: HTMLDivElement;
let root: Root;
let client: QueryClient;
let latest: Action;

/** Hands the hook's current value to the test once it has rendered. */
function Probe() {
  const action = useFleetAction();
  useEffect(() => { latest = action; });
  return null;
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  for (const notify of Object.values(toast)) notify.mockClear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  act(() => root.render(createElement(QueryClientProvider, { client }, createElement(Probe))));
});

afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = "";
});

describe("useFleetAction with a plain success message", () => {
  it("shows exactly that message as one success toast, refreshes the fleet views and clears pending", async () => {
    const invalidate = vi.spyOn(client, "invalidateQueries");
    await act(async () => {
      await latest.run("retire", async () => {
        await Promise.resolve();
      }, "Machine retired.");
    });
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(toast.success).toHaveBeenCalledWith("Machine retired.");
    expect(toast.info).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["fleet"] });
    expect(latest.pending).toBeNull();
  });

  it("reports a failure as one error toast, never the success message, and still refreshes", async () => {
    const invalidate = vi.spyOn(client, "invalidateQueries");
    await act(async () => {
      await latest.run("retire", () => Promise.reject(new Error("Disk is full.")), "Machine retired.");
    });
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith("Disk is full.");
    expect(toast.success).not.toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["fleet"] });
    expect(latest.pending).toBeNull();
  });

  it("marks the action pending while it runs", async () => {
    let finish: () => void = () => undefined;
    const running = new Promise<void>((resolve) => { finish = resolve; });
    let started: Promise<void> = Promise.resolve();
    await act(async () => { started = latest.run("approve", () => running, "Approved."); });
    expect(latest.pending).toBe("approve");
    await act(async () => { finish(); await started; });
    expect(latest.pending).toBeNull();
  });
});
