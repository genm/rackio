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

test("Network does not invent an automatic setting while the local agent is down", async ({
  mount,
}) => {
  const component = await mount(<SettingsShellFixture start="network" />);
  await expect(component.getByRole("heading", { name: "Network" })).toBeVisible();
  await expect(component.getByRole("alert")).toContainText("Fixture agent is stopped");
  await expect(component.getByRole("button", { name: "Reload settings" })).toBeEnabled();
  await expect(component.getByRole("button", { name: "Save port" })).toHaveCount(0);
  await expect(component.getByText("Automatically assigned")).toHaveCount(0);
  await expect(component.getByRole("note")).toContainText(
    "Network settings require a working local agent",
  );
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

test("edits policy, addresses and port without claiming an implicit restart", async ({
  mount,
  page,
}) => {
  await page.setViewportSize({ width: 730, height: 600 });
  const panel = await mount(<SettingsShellFixture start="network" online />);
  await panel.getByLabel("Connection mode").selectOption("relay");
  await panel.getByLabel("Relay URL").fill("https://relay.example.test");
  await panel.getByLabel("Pinned CA file (optional)").fill("/etc/rackio/ca.pem");
  await panel.getByRole("button", { name: "Save policy" }).click();
  await expect(panel.getByText(/Connection policy saved/)).toBeVisible();
  await panel.getByLabel("IP address and UDP port").fill("[2001:db8::1]:4000");
  await panel.getByRole("button", { name: "Add address" }).click();
  await expect(panel.getByText(/Address added/)).toBeVisible();
  await panel.getByLabel("Port assignment").selectOption("fixed");
  await panel.getByLabel("Fixed port").fill("41000");
  await panel.getByRole("button", { name: "Save port" }).click();
  await expect(panel.getByText("41000", { exact: true })).toBeVisible();
  await panel.getByRole("button", { name: "Remove [2001:db8::1]:4000" }).click();
  await expect(panel.getByText(/Address removed/)).toBeVisible();
  await panel.getByRole("button", { name: "Advanced" }).click();
  await expect(panel.getByText("required", { exact: true })).toBeVisible();
});
