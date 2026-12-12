/**
 * #363: the machine page's "Latest measurement" shows the host's I/O pressure and disk latency, and
 * on a desktop those values must read in full. The group sits in the 296 px side panel from 1024 px
 * up, which leaves a 159 px value column, and `PropertyRow` clips its value to one line (`sm:truncate`)
 * unless the caller lets it wrap. jsdom cannot see a clipped line and `mobile.spec.ts` only renders
 * at phone widths (where the cell wraps), so this renders the page at desktop and tablet widths with
 * a loaded measurement and checks that no row of the group is cut off (`scrollWidth` within
 * `clientWidth`) and that the full text is also its `title`. Run after `npm run build`.
 *
 * The measurement is made up (the recording's host has no I/O data): the brief's loaded host, with
 * a full avg300 of 6.5 % and two disks, and then the eight disks a sample may carry at most.
 */
import { expect, test } from "@playwright/test";

import { type EditAnswer, open } from "./api";

const HOST_I = "0f000001-0000-4000-8000-000000000001";
const PRESSURE = { someAvg10BasisPoints: 700, someAvg60BasisPoints: 750, someAvg300BasisPoints: 801, fullAvg10BasisPoints: 600, fullAvg60BasisPoints: 640, fullAvg300BasisPoints: 650 };
const TWO_DISKS = [
  { device: "sda", awaitMicros: 2000, utilBasisPoints: 3000 },
  { device: "nvme0n1", awaitMicros: 13000, utilBasisPoints: 7800 },
];
const EIGHT_DISKS = Array.from({ length: 8 }, (_, index) => ({ device: `nvme${index}n1`, awaitMicros: 13000, utilBasisPoints: 7800 }));

const loadedMeasurement = (ioDisks: typeof TWO_DISKS): EditAnswer => (path, body) => {
  if (path.split("?")[0] !== `/api/v1/fleet/hosts/${HOST_I}`) return body;
  const host = body as { item: { latestRootMeasurement: Record<string, unknown> } };
  host.item.latestRootMeasurement.ioPressure = PRESSURE;
  host.item.latestRootMeasurement.ioDisks = ioDisks;
  return host;
};

const CASES = [
  { name: "a desktop with two disks", width: 1280, disks: TWO_DISKS },
  { name: "a desktop with eight disks", width: 1280, disks: EIGHT_DISKS },
  { name: "a tablet with eight disks", width: 768, disks: EIGHT_DISKS },
];

for (const { name, width, disks } of CASES) {
  test(`the machine page's I/O rows read in full on ${name}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, { path: `/fleet/machines/${HOST_I}`, role: "admin", theme: "light", ready: "text=Latest measurement", edit: loadedMeasurement(disks) });

    const rows = await page.locator("dl:has(> div > dt:text-is('I/O pressure')) > div").evaluateAll((elements) =>
      elements.map((row) => {
        const value = row.querySelector("dd") as HTMLElement;
        return { label: row.querySelector("dt")?.textContent ?? "", text: value.textContent ?? "", title: value.getAttribute("title"), scrollWidth: value.scrollWidth, clientWidth: value.clientWidth };
      }),
    );

    // The group shows the new rows, with the values the measurement carries.
    const pressure = rows.find((row) => row.label === "I/O pressure");
    const diskRow = rows.find((row) => row.label === "Disk I/O");
    expect(pressure?.text).toContain("6.5% full");
    expect(diskRow?.text).toContain("nvme0n1 78% busy, 13 ms per I/O");
    expect(diskRow?.text.split("; ")).toHaveLength(disks.length);

    // No row of the group is cut off, and the two I/O rows carry their full text as the title.
    const clipped = rows.filter((row) => row.scrollWidth > row.clientWidth).map((row) => `${row.label}: needs ${row.scrollWidth}px of ${row.clientWidth}px`);
    expect(clipped, "rows cut off at the edge of the value column").toEqual([]);
    expect(pressure?.title).toBe(pressure?.text);
    expect(diskRow?.title).toBe(diskRow?.text);
  });
}
