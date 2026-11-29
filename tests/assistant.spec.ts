import { test, expect } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";

// Development-only preview of the desktop assistant card (no native IPC).
for (const [name, query] of [
  ["new", "kind=new"],
  ["update", "kind=update"],
  ["add-locked", "kind=add&locked"],
  ["retype", "kind=new&retype"],
] as const) {
  test(`assistant card: ${name}`, async ({ page }) => {
    await page.setViewportSize({ width: 344, height: 260 });
    await page.goto(`/assistant.html?${query}`);
    const card = page.getByRole("dialog");
    await expect(card).toBeVisible();
    await expect(card).toContainText("github.com");
    await expect(card).toContainText("alex@example.test");
    if (name === "update") {
      await expect(card.getByRole("button", { name: "Replace", exact: true })).toBeVisible();
      await expect(card.getByRole("button", { name: "Add", exact: true })).toBeVisible();
      await expect(card.getByRole("button", { name: "New item", exact: true })).toBeVisible();
    }
    if (name === "retype") await expect(card.getByLabel(/Type it to save/)).toBeVisible();
    // The whole card fits the narrow widget window.
    expect(await card.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    expect((await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa"]).analyze()).violations).toEqual([]);
    for (const scheme of ["dark", "light"] as const) {
      await page.emulateMedia({ colorScheme: scheme });
      await page.reload();
      await expect(page.getByRole("dialog")).toBeVisible();
      await page.screenshot({ path: `artifacts/assistant-${name}-${scheme}.png` });
    }
  });
}
