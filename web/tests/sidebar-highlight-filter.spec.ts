import type { Page } from "@playwright/test";
import { test, expect } from "./helpers/mockedTest";
import { mockRepoAppearances } from "./helpers/apiMocks";
import { installSidebarMocks } from "./helpers/sidebarMocks";
import { openMobileSidebar } from "./helpers/sidebar";
import { iPhone13 } from "./helpers/viewports";

async function setup(page: Page) {
  await installSidebarMocks(page, {
    sessions: [
      { id: "red-one", title: "Fix login", project_path: "/tmp/one", branch: "fix/login", fields: { color: "red" } },
      {
        id: "green-one",
        title: "Update docs",
        project_path: "/tmp/one",
        branch: "docs/guide",
        fields: { color: "green" },
      },
      { id: "red-two", title: "Fix tests", project_path: "/tmp/two", branch: "fix/tests", fields: { color: "red" } },
      { id: "plain", title: "Unhighlighted", project_path: "/tmp/two", branch: "main" },
    ],
  });
  await mockRepoAppearances(page, { "/tmp/one": { color: "sky" }, "/tmp/two": { color: "rose" } });
  await page.goto("/");
}

async function openFilter(page: Page, tap = false) {
  const view = page.getByTestId("sidebar-view-toggle");
  const filter = page.getByTestId("sidebar-filter-toggle");
  if (tap) {
    await view.tap();
    await filter.tap();
  } else {
    await view.click();
    await filter.click();
  }
}

test("highlight filters narrow rows under both groupings and clear with the bar", async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await setup(page);
  const rows = page.getByTestId("sidebar-session-row");
  await expect(rows).toHaveCount(4);
  await openFilter(page);
  const input = page.getByTestId("sidebar-filter-input");
  await expect(input).toBeFocused();
  const red = page.getByRole("button", { name: /^Filter sessions by Red/ });
  await red.focus();
  await page.keyboard.press("Space");
  await expect(red).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(2);
  await page.getByRole("button", { name: "Filter projects by Sky" }).click();
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText("Fix login");
  const view = page.getByTestId("sidebar-view-toggle");
  for (const target of ["group", "project"] as const) {
    await view.click();
    await page.getByTestId(`sidebar-view-group-${target}`).click();
    await expect(view).toHaveAttribute("data-group-by", target);
    await expect(rows).toHaveCount(1);
    await expect(rows).toContainText("Fix login");
  }
  await page.screenshot({ path: testInfo.outputPath("highlight-filters-desktop.png") });
  await input.fill("tests");
  await expect(page.getByTestId("sidebar-filter-empty")).toBeVisible();
  // Hiding the bar drops every filter it held.
  await input.fill("");
  await input.press("Escape");
  await expect(input).toHaveCount(0);
  await expect(rows).toHaveCount(4);
  await openFilter(page);
  await expect(page.getByTestId("sidebar-filter-input")).toHaveValue("");
  await expect(red).toHaveAttribute("aria-pressed", "false");
});

test.describe("mobile highlight filters", () => {
  test.use(iPhone13);

  test("swatches remain tappable without overflowing the sidebar", async ({ page }, testInfo) => {
    await setup(page);
    await openMobileSidebar(page);
    await openFilter(page, true);
    const sidebar = page.locator('[role="navigation"][aria-label="Sessions sidebar"]');
    const none = sidebar.getByRole("button", { name: "Filter sessions with no highlight" });
    await none.tap();
    await expect(page.getByTestId("sidebar-session-row")).toHaveCount(1);
    await expect(page.getByTestId("sidebar-session-row")).toContainText("Unhighlighted");
    const rose = sidebar.getByRole("button", { name: "Filter projects by Rose" });
    await rose.tap();
    await expect(rose).toHaveAttribute("aria-pressed", "true");
    const box = (await none.boundingBox())!;
    expect(box.width).toBeGreaterThanOrEqual(32);
    expect(box.height).toBeGreaterThanOrEqual(32);
    await expect.poll(() => sidebar.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await page.screenshot({ path: testInfo.outputPath("highlight-filters-mobile.png") });
    await sidebar.getByRole("button", { name: "All sessions highlights" }).tap();
    await sidebar.getByRole("button", { name: "All projects highlights" }).tap();
    await expect(page.getByTestId("sidebar-session-row")).toHaveCount(4);
  });
});
