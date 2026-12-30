// @vitest-environment jsdom
/** Pool settings → Fleet execution: the in-memory /tmp switch and the size of that /tmp (#502). */
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { FleetExecutionSection } from "../src/features/fleet/fleet-profile-section";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children?: unknown; to?: string }) => createElement("a", { href: String(to) }, children as never),
}));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));
vi.mock("sonner", () => ({ toast }));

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
  toast.success.mockClear();
});

async function settle() {
  for (let index = 0; index < 5; index += 1) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
}

const platforms = [{
  id: "00000001-0000-4000-8000-000000000001", revision: 1, runtimeKind: "docker", executionOs: "linux", architecture: "x64",
  image: "runner:fixture", requiresDockerSocket: false,
}];

const text = () => document.body.textContent ?? "";

/** Opens the section on a pool the server returns with `stored`; `refusal` is its answer to a save, which otherwise succeeds. */
async function open(stored: Record<string, unknown>, refusal?: Record<string, unknown>) {
  const item = { enabled: false, placement: "machines", mode: "ephemeral", cpuMillis: 2000, diskBytes: 0, platforms, targetIds: [], ...stored };
  const saves: Record<string, unknown>[] = [];
  vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
    if (init?.method !== "PUT") return Response.json({ item });
    const body = JSON.parse(String(init.body)) as Record<string, unknown>;
    saves.push(body);
    return refusal ? Response.json(refusal, { status: 400 }) : Response.json({ item: { ...item, ...body, platforms } });
  }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => root.render(createElement(QueryClientProvider, { client },
    createElement(FleetExecutionSection, { dockerImage: "runner:fixture", poolId: "pool-1" }))));
  await settle();
  expect(text(), "the section takes the server's settings").not.toContain("Couldn’t load fleet settings");
  return saves;
}

function tmpSwitch() {
  const found = document.querySelector<HTMLButtonElement>('button[role=switch][aria-label="In-memory /tmp"]');
  if (!found) throw new Error('No "In-memory /tmp" switch');
  return found;
}

function field(label: string) {
  const found = [...document.querySelectorAll("label")].find((item) => item.textContent === label);
  const input = found && document.getElementById(found.htmlFor);
  if (!(input instanceof HTMLInputElement)) throw new Error(`No "${label}" field`);
  return input;
}

const toggle = () => act(() => { tmpSwitch().click(); });

function type(label: string, value: number) {
  const input = field(label);
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, String(value));
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function save() {
  await act(async () => { (document.getElementById("fleet-profile-form") as HTMLFormElement).requestSubmit(); });
  await settle();
}

describe("pool settings: the in-memory /tmp", () => {
  it("shows the size disabled while it is off, and saves without a size however small the memory is", async () => {
    // A server from before #502 sends no size.
    const saves = await open({ memoryMib: 1024, inMemoryTmp: false });
    expect(tmpSwitch().getAttribute("aria-checked")).toBe("false");
    expect(field("/tmp size").disabled).toBe(true);
    expect(field("/tmp size").value).toBe("1024");
    expect(text()).toContain("Turn on In-memory /tmp to change the size.");
    expect(text()).not.toContain("half of Memory per runner.");

    await save();
    expect(saves).toHaveLength(1);
    expect(saves[0]).toMatchObject({ inMemoryTmp: false });
    expect(saves[0]).not.toHaveProperty("inMemoryTmpMib");
    expect(toast.success).toHaveBeenCalledTimes(1);
  });

  it("shows the pool's size and its limit, and saves the size typed", async () => {
    const saves = await open({ memoryMib: 8192, inMemoryTmp: true, inMemoryTmpMib: 2048 });
    expect(tmpSwitch().getAttribute("aria-checked")).toBe("true");
    expect(field("/tmp size").value).toBe("2048");
    expect(text()).toContain("at most half, 4096 MB");
    type("Memory per runner", 6144);
    expect(text()).toContain("at most half, 3072 MB");

    type("/tmp size", 3072);
    await save();
    expect(saves).toEqual([expect.objectContaining({ memoryMib: 6144, inMemoryTmp: true, inMemoryTmpMib: 3072 })]);
  });

  const tooBig = "At most 512 MB, half of Memory per runner. Lower the size or raise the memory.";
  const tooBigCallout = "/tmp size: at most 512 MB, half of Memory per runner.";
  it.each([
    {
      why: "a size over half of the memory", stored: { memoryMib: 1024, inMemoryTmp: true, inMemoryTmpMib: 512 },
      change: () => type("/tmp size", 513), error: tooBig, callout: tooBigCallout,
    },
    {
      why: "memory lowered below twice the size", stored: { memoryMib: 4096, inMemoryTmp: true, inMemoryTmpMib: 1024 },
      change: () => type("Memory per runner", 1024), error: tooBig, callout: tooBigCallout,
    },
    {
      why: "the switch turned on with too little memory", stored: { memoryMib: 1024, inMemoryTmp: false, inMemoryTmpMib: 1024 },
      change: toggle, error: tooBig, callout: tooBigCallout,
    },
    {
      why: "a size of 0", stored: { memoryMib: 4096, inMemoryTmp: true, inMemoryTmpMib: 1024 },
      change: () => type("/tmp size", 0), error: "Enter at least 1 MB, or turn In-memory /tmp off.", callout: "/tmp size: enter at least 1 MB.",
    },
  ])("says at once what is wrong with $why, and sends no save", async ({ stored, change, error, callout }) => {
    const saves = await open(stored);
    expect(text()).not.toContain(error);
    change();
    expect(text()).toContain(error);

    await save();
    expect(saves).toEqual([]);
    expect(text()).toContain("Could not save");
    expect(text()).toContain(callout);
  });

  it("names the size when the server refuses it", async () => {
    const saves = await open({ memoryMib: 4096, inMemoryTmp: true, inMemoryTmpMib: 1024 }, {
      code: "invalid_request", message: "Invalid fleet request", requestId: platforms[0]?.id,
      details: { kind: "invalid_field", field: "inMemoryTmpMib" },
    });
    await save();
    expect(saves).toHaveLength(1);
    expect(text()).toContain("/tmp size must be at least 1 MB and at most half of Memory per runner.");
  });
});
