import { expect, test } from "@playwright/experimental-ct-react";

import { SettingsShellFixture } from "./SettingsShell.fixture";

test("lists every section and marks the current one", async ({ mount }) => {
  const component = await mount(<SettingsShellFixture />);
  const nav = component.getByRole("navigation", { name: "Settings sections" });
  for (const name of ["General", "Machines", "Alerts", "Network", "Advanced"]) {
    await expect(nav.getByRole("button", { name })).toBeVisible();
  }
  await expect(nav.getByRole("button", { name: "General" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(nav.getByRole("button", { name: "Alerts" })).not.toHaveAttribute("aria-current");
});

test("a section without a page says so and names the working alternative", async ({ mount }) => {
  const component = await mount(<SettingsShellFixture start="network" />);
  await expect(component.getByRole("heading", { name: "Network" })).toBeVisible();
  await expect(component.getByRole("note")).toContainText("cannot be changed here yet");
  await expect(component.getByText("rackio listen-port set 47123")).toBeVisible();
  // No control that does nothing is rendered for an unbuilt section.
  await expect(component.getByRole("textbox")).toHaveCount(0);
  await expect(component.getByRole("checkbox")).toHaveCount(0);
});

test("opens the Alerts editor and keeps navigation usable from the keyboard", async ({
  mount,
  page,
}) => {
  const component = await mount(<SettingsShellFixture />);
  const alerts = component.getByRole("navigation").getByRole("button", { name: "Alerts" });
  await alerts.focus();
  await page.keyboard.press("Enter");
  await expect(component.getByRole("heading", { name: "Alerts" })).toBeFocused();
  await expect(component.getByText("This machine", { exact: true })).toBeVisible();
  await expect(component.getByLabel("Evaluate health thresholds on this machine")).toBeVisible();
});

test("returns to the dashboard", async ({ mount }) => {
  const component = await mount(<SettingsShellFixture />);
  await component.getByRole("button", { name: "← Dashboard" }).click();
  await expect(component.getByText("dashboard")).toBeVisible();
});

test("shows notification settings in General without exposing a fake login toggle", async ({
  mount,
}) => {
  const component = await mount(<SettingsShellFixture />);
  const general = component.getByRole("region", { name: "General" });
  await expect(general.getByRole("button", { name: "Notifications off" })).toHaveAttribute(
    "aria-pressed",
    "false",
  );
  await expect(general.getByLabel("Notify at")).toHaveValue("critical");
  await expect(general.getByRole("note")).toContainText("Launch at login and appearance");
  await expect(general.getByRole("switch")).toHaveCount(0);
});
