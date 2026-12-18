// @vitest-environment jsdom
/**
 * #397: "Start accepting runners now", the one shared lift component the machine page and the
 * machine list both render (`src/features/fleet/start-gate-lift.tsx`, `StartGateLift`, given the
 * machine's read as `host`). It shows only on a full machine read with a start gate set, asks
 * first with the failure count and the time the gate would otherwise lift, then sends the lift
 * (no body) and reports the outcome in one toast. Copy is the approved wireframe's
 * (`docs/handoffs/397/wireframe.html`, section 7).
 */
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Fragment, act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import fixture from "./fixtures/fleet-query-contracts.json";
import { ConfirmHost } from "../src/components/confirm-dialog";
import { hostQueryResultSchema, type HostReadV1 } from "../src/features/fleet/query-contracts";
import { StartGateLift } from "../src/features/fleet/start-gate-lift";
import { formatDateTime } from "../src/lib/utils";

const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), message: vi.fn(), warning: vi.fn() }));
vi.mock("sonner", () => ({ toast }));

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined;
}

const hostId = "00000001-0000-4000-8000-000000000001";
const until = "2026-10-09T12:05:00.000Z";

type FixtureHost = { item: Record<string, unknown> };

/** The fixture's full machine read, named build-07, with `startGate` as given. */
function machine(startGate: Record<string, unknown> | null): HostReadV1 {
  const body = structuredClone(fixture.hostResults[0]) as unknown as FixtureHost;
  body.item.name = "build-07";
  body.item.startGate = startGate;
  return hostQueryResultSchema.parse(body).item;
}

/** Set aside after four failures (not the minimum three, so the count must come from the read). */
const gated = () => machine({
  failures: 4, windowMinutes: 15, since: "2026-10-09T11:50:00.000Z", until,
  message: "Not accepting new runners: 4 start failures in the last 15 minutes.",
});

/** The server's answer to a lift: the status and the machine's new read. */
function answer(status: "lifted" | "not_gated") {
  const body = structuredClone(fixture.hostResults[0]) as unknown as FixtureHost;
  body.item.name = "build-07";
  body.item.startGate = null;
  return Response.json({ status, item: body.item });
}

let container: HTMLDivElement;
let root: Root;
let client: QueryClient;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  for (const notify of Object.values(toast)) notify.mockClear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
});

afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

async function render(host: HostReadV1) {
  await act(async () => root.render(
    createElement(QueryClientProvider, { client }, createElement(Fragment, null, createElement(ConfirmHost), createElement(StartGateLift, { host }))),
  ));
}

/** Waits for the dialog's next-task open, in-flight fetches and the state updates after them. */
async function settle() {
  for (let index = 0; index < 5; index += 1) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
}

const findButton = (name: string, scope: ParentNode = document) =>
  [...scope.querySelectorAll("button")].find((element) => element.textContent?.trim() === name) ?? null;
const click = (element: HTMLElement) => act(() => { element.click(); });

function dialog() {
  const element = document.querySelector<HTMLElement>("[role=dialog]");
  if (!element) throw new Error("no confirmation dialog");
  const text = (attribute: string) => document.getElementById(element.getAttribute(attribute) ?? "")?.textContent ?? "";
  return { element, title: text("aria-labelledby"), description: text("aria-describedby") };
}

/** Clicks the button and answers the confirmation with its "Start accepting" button. */
async function liftAndConfirm() {
  const button = findButton("Start accepting runners now");
  if (!button) throw new Error("no lift button");
  click(button);
  await settle();
  const confirm = findButton("Start accepting", dialog().element);
  if (!confirm) throw new Error("no Start accepting button in the confirmation");
  click(confirm);
  await settle();
}

const posts = (fetcher: ReturnType<typeof vi.fn>) => fetcher.mock.calls as Array<[string, RequestInit]>;

describe("Start accepting runners now", () => {
  it("is offered only on a full machine read while its start gate is set", async () => {
    await render(gated());
    expect(findButton("Start accepting runners now")).not.toBeNull();

    // No gate: nothing at all, not a disabled button.
    await render(machine(null));
    expect(findButton("Start accepting runners now")).toBeNull();

    // Not an operator: the limited read carries no gate, so no button either.
    await render(hostQueryResultSchema.parse(fixture.hostResults[1]).item);
    expect(findButton("Start accepting runners now")).toBeNull();
  });

  it("asks first, with the failure count and when the gate would otherwise lift, and Cancel sends nothing", async () => {
    const fetcher = vi.fn(() => Promise.resolve(answer("lifted")));
    vi.stubGlobal("fetch", fetcher);
    await render(gated());

    const button = findButton("Start accepting runners now");
    if (!button) throw new Error("no lift button");
    click(button);
    await settle();
    const asked = dialog();
    expect(asked.title).toBe("Start accepting runners now?");
    expect(asked.description).toContain("build-07");
    expect(asked.description).toContain("4 start failures in the last 15 minutes");
    expect(asked.description).toContain(`reconsidered at ${formatDateTime(until)}`);
    expect(findButton("Start accepting", asked.element)).not.toBeNull();

    const cancel = findButton("Cancel", asked.element);
    if (!cancel) throw new Error("no Cancel button");
    click(cancel);
    await settle();
    expect(fetcher).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
  });

  it("lifts the gate with a bare POST, says so once, and refreshes every fleet view", async () => {
    const fetcher = vi.fn(() => Promise.resolve(answer("lifted")));
    vi.stubGlobal("fetch", fetcher);
    const invalidate = vi.spyOn(client, "invalidateQueries");
    await render(gated());
    await liftAndConfirm();

    expect(fetcher).toHaveBeenCalledTimes(1);
    const [path, init] = posts(fetcher)[0] ?? [];
    expect(path).toBe(`/api/v1/fleet/hosts/${hostId}/start-gate/lift`);
    expect(init?.method).toBe("POST");
    // No body, no expectedRevision and no Idempotency-Key.
    expect(init?.body ?? null).toBeNull();
    expect(new Headers(init?.headers).get("Idempotency-Key")).toBeNull();

    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(toast.success).toHaveBeenCalledWith("build-07 is accepting new runners again.");
    expect(toast.info).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalledWith(expect.objectContaining({ queryKey: ["fleet"] }));
  });

  it("tells a machine that was no longer set aside with a neutral notice, not a success", async () => {
    vi.stubGlobal("fetch", vi.fn(() => Promise.resolve(answer("not_gated"))));
    const invalidate = vi.spyOn(client, "invalidateQueries");
    await render(gated());
    await liftAndConfirm();

    expect(toast.info).toHaveBeenCalledTimes(1);
    expect(toast.info).toHaveBeenCalledWith("build-07 was already accepting new runners. Nothing changed.");
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
    // The stale callout still goes: the views refetch.
    expect(invalidate).toHaveBeenCalledWith(expect.objectContaining({ queryKey: ["fleet"] }));
  });

  it("reports a refusal and keeps the button for a retry", async () => {
    vi.stubGlobal("fetch", vi.fn(() => Promise.resolve(Response.json(
      { code: "forbidden", message: "Forbidden", requestId: hostId, details: null }, { status: 403 },
    ))));
    await render(gated());
    await liftAndConfirm();

    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(toast.error).toHaveBeenCalledWith("Only system administrators can do this.");
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.info).not.toHaveBeenCalled();
    const button = findButton("Start accepting runners now");
    expect(button).not.toBeNull();
    expect(button?.disabled).toBe(false);
  });

  it("says Starting… and is disabled while the lift runs", async () => {
    let respond: (response: Response) => void = () => undefined;
    vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((resolve) => { respond = resolve; })));
    await render(gated());
    await liftAndConfirm();

    const pending = findButton("Starting…");
    expect(pending).not.toBeNull();
    expect(pending?.disabled).toBe(true);

    await act(async () => { respond(answer("lifted")); });
    await settle();
    expect(findButton("Starting…")).toBeNull();
    expect(toast.success).toHaveBeenCalledTimes(1);
  });
});
