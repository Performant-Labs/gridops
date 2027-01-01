/**
 * #448: how the row of a runner that keeps a place GitHub gives no answer about looks at each width,
 * and what the pointer does on its badge. jsdom applies no CSS and has no layout, so it can't see
 * either; what the screens say is `tests/held-places.test.ts`. Run after `npm run build`.
 */
import { expect, test } from "@playwright/test";

import { open } from "./api";
import { HELD_MARK, HELD_POOL_PATH, HELD_REPOSITORY, HELD_RUNNER, heldPlaces } from "./held-places";

test("the mark shows once at every width, in place of the repository only on a phone", async ({ page }) => {
  await open(page, { path: "/runners", role: "admin", theme: "light", ready: `text=${HELD_RUNNER}`, edit: heldPlaces });
  for (const { width, repositories } of [{ width: 360, repositories: 0 }, { width: 700, repositories: 1 }, { width: 1280, repositories: 1 }]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByText(HELD_MARK).filter({ visible: true }), `the mark at ${width} px`).toHaveCount(1);
    await expect(page.getByText(HELD_REPOSITORY).filter({ visible: true }), `the repository at ${width} px`).toHaveCount(repositories);
  }
});

// The pool's Overview shares the window with its properties panel, so its rows are much narrower than
// the Runners page's at the same window width.
for (const { place, path } of [{ place: "the Runners page", path: "/runners" }, { place: "the pool's Overview", path: HELD_POOL_PATH }]) {
  test(`the mark leaves the runner's name readable at every width on ${place}`, async ({ page }) => {
    // Opened wide: a name squeezed to nothing counts as hidden, and `open` would wait for it in vain.
    await page.setViewportSize({ width: 1920, height: 900 });
    await open(page, { path, role: "admin", theme: "light", ready: `text=${HELD_RUNNER}`, edit: heldPlaces });
    const name = page.getByText(HELD_RUNNER, { exact: true });
    for (const width of [360, 640, 768, 1024, 1100, 1280, 1366]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByText(HELD_MARK).filter({ visible: true }), `the mark at ${width} px`).toHaveCount(1);
      // A cut-off name ends in an ellipsis: its text is wider than its box, which may have no width left.
      await expect
        .poll(() => name.evaluate((element) => element.clientWidth > 0 && element.scrollWidth <= element.clientWidth), { message: `the name is cut off at ${width} px` })
        .toBe(true);
    }
  });
}

test("the badge tells more on hover, and a click on it opens the runner's details as the row does", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await open(page, { path: "/runners", role: "admin", theme: "light", ready: `text=${HELD_RUNNER}`, edit: heldPlaces });
  const box = await page.getByText(HELD_MARK).filter({ visible: true }).boundingBox({ timeout: 5_000 });
  if (!box) throw new Error("The badge has no box");
  // By position: whatever lies there gets the pointer, as for a person.
  const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
  await page.mouse.move(x, y);
  await expect(page.getByRole("tooltip")).toContainText(/^GitHub has given no answer about this runner since .+\. Its place is held\. Open the row for the steps to clear it\.$/);
  await page.mouse.click(x, y);
  await expect(page.getByRole("dialog")).toContainText("GitHub gives no answer about this runner");
});
