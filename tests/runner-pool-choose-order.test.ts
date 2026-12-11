// @vitest-environment jsdom
/**
 * "Choose first" and "Choose last" on the runner pool forms (#310), driven through the rendered
 * routes: both forms show the two switches in the Autoscaling section, send both values, and refuse
 * both on with the server's message, sending nothing. Requests are read where they leave `api()`,
 * after the submit-time schema parse.
 */
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement, type ComponentType } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createOptions, input, pick, poolFormFetch, settingsPool, settle, submitForm, type } from "./fixtures/pool-forms";

const loaderData = vi.hoisted(() => ({ current: undefined as unknown }));

vi.mock("@tanstack/react-router", () => ({
  createFileRoute: () => (options: Record<string, unknown>) => ({ options, useLoaderData: () => loaderData.current }),
  getRouteApi: () => ({ useLoaderData: () => loaderData.current }),
  Link: ({ children, to }: { children?: unknown; to?: string }) => createElement("a", { href: String(to) }, children as never),
  useNavigate: () => vi.fn(),
}));
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

import { TooltipProvider } from "../src/components/ui/tooltip";
import { Route as NewPoolRoute } from "../src/routes/_app/runner-pools.new";
import { Route as PoolSettingsRoute } from "../src/routes/_app/runner-pools.$poolId.settings";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean | undefined;
}

class NoopResizeObserver { observe() {} unobserve() {} disconnect() {} }

const BOTH = "A pool can't be both Choose first and Choose last.";

let container: HTMLDivElement;
let root: Root;
let fetcher: ReturnType<typeof vi.fn>;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", NoopResizeObserver);
  fetcher = vi.fn(async (url: string, init?: RequestInit) => poolFormFetch(url, init));
  vi.stubGlobal("fetch", fetcher);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

async function renderPage(route: unknown, data: unknown) {
  loaderData.current = data;
  const page = (route as { options: { component: ComponentType } }).options.component;
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => root.render(createElement(QueryClientProvider, { client }, createElement(TooltipProvider, null, createElement(page)))));
  await settle();
}

const requests = (method: string, url: string) => (fetcher.mock.calls as Array<[string, RequestInit | undefined]>)
  .filter(([callUrl, init]) => callUrl === url && (init?.method ?? "GET") === method)
  .map(([, init]) => (init?.body === undefined ? undefined : JSON.parse(String(init.body))) as Record<string, unknown> | undefined);

/** The switch whose accessible name (aria-label, aria-labelledby, label[for] or wrapping label) is `name`. */
function switchNamed(name: string) {
  return [...document.querySelectorAll<HTMLElement>("[role=switch]")].find((element) => {
    const labelledBy = (element.getAttribute("aria-labelledby") ?? "").split(/\s+/).map((id) => (id ? document.getElementById(id)?.textContent?.trim() ?? "" : ""));
    const forLabels = [...document.querySelectorAll<HTMLLabelElement>("label[for]")].filter((label) => element.id && label.htmlFor === element.id).map((label) => label.textContent?.trim() ?? "");
    return [element.getAttribute("aria-label") ?? "", ...labelledBy, ...forLabels].includes(name);
  }) ?? null;
}

function choiceSwitch(name: "Choose first" | "Choose last") {
  const found = switchNamed(name);
  if (!found) throw new Error(`No switch named "${name}"`);
  return found;
}

/** The heading of the form section a control sits in. */
const sectionOf = (element: HTMLElement) => element.closest("section")?.querySelector("h2")?.textContent ?? null;

const toggle = (name: "Choose first" | "Choose last") => act(() => choiceSwitch(name).click());

async function fillNewPool() {
  type(input("#pool-name"), "linux-host-i");
  await pick("Targets", "octo-org/app");
}

describe("New pool: Choose first and Choose last", () => {
  it("shows both switches, off, in the Autoscaling section and sends both", async () => {
    await renderPage(NewPoolRoute, createOptions());
    for (const name of ["Choose first", "Choose last"] as const) {
      expect(choiceSwitch(name).getAttribute("aria-checked"), name).toBe("false");
      expect(sectionOf(choiceSwitch(name)), name).toBe("Autoscaling");
    }

    await fillNewPool();
    await submitForm();
    expect(requests("POST", "/api/v1/runner-pools")).toEqual([expect.objectContaining({ chooseFirst: false, chooseLast: false })]);
  });

  it("sends Choose first when it is on", async () => {
    await renderPage(NewPoolRoute, createOptions());
    await fillNewPool();
    toggle("Choose first");
    expect(choiceSwitch("Choose first").getAttribute("aria-checked")).toBe("true");
    await submitForm();
    expect(requests("POST", "/api/v1/runner-pools")).toEqual([expect.objectContaining({ chooseFirst: true, chooseLast: false })]);
  });

  it("refuses both on with the server's message and sends nothing", async () => {
    await renderPage(NewPoolRoute, createOptions());
    await fillNewPool();
    toggle("Choose first");
    toggle("Choose last");
    await submitForm();
    expect(requests("POST", "/api/v1/runner-pools")).toHaveLength(0);
    expect(document.body.textContent).toContain("Could not create the pool");
    expect(document.body.textContent).toContain(BOTH);
  });
});

describe("Pool settings: Choose first and Choose last", () => {
  it("starts the switches from the pool, in the Autoscaling section, and saves both", async () => {
    await renderPage(PoolSettingsRoute, settingsPool({ chooseFirst: false, chooseLast: true }));
    expect(choiceSwitch("Choose first").getAttribute("aria-checked")).toBe("false");
    expect(choiceSwitch("Choose last").getAttribute("aria-checked")).toBe("true");
    expect(sectionOf(choiceSwitch("Choose last"))).toBe("Autoscaling");

    toggle("Choose last");
    toggle("Choose first");
    await submitForm();
    expect(requests("PUT", "/api/v1/runner-pools/pool-1")).toEqual([expect.objectContaining({ chooseFirst: true, chooseLast: false })]);
  });

  it("refuses both on with the server's message and saves nothing", async () => {
    await renderPage(PoolSettingsRoute, settingsPool({ chooseFirst: true, chooseLast: false }));
    toggle("Choose last");
    await submitForm();
    expect(requests("PUT", "/api/v1/runner-pools/pool-1")).toHaveLength(0);
    expect(document.body.textContent).toContain("Could not save");
    expect(document.body.textContent).toContain(BOTH);
  });
});
