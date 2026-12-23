import { expect, test } from "@playwright/experimental-ct-react";

import { AlertsSettingsFixture } from "./AlertsSettings.fixture";

const calls = (page: { evaluate: <T>(fn: () => T) => Promise<T> }) =>
  page.evaluate(() => (window as unknown as { __alertCalls: unknown[] }).__alertCalls);

test("shows this machine's rules with source, units and sustained windows", async ({ mount }) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await expect(component.getByText("This machine", { exact: true })).toBeVisible();
  await expect(component.getByText(/managed on that machine/)).toBeVisible();
  await expect(
    component.getByText(
      "Warning when disk usage is at or above 90 % for 3 samples (nominally 6 s)",
    ),
  ).toBeVisible();
  await expect(component.getByText(/for 150 samples \(nominally 5 min\)/)).toBeVisible();
  await expect(component.getByText("Built-in").first()).toBeVisible();
  await expect(component.getByText("Customized")).toBeVisible();
  await expect(component.getByText("Custom rule")).toBeVisible();
  // Hardware-relative temperature wording, not an invented absolute threshold.
  await expect(component.getByText(/limit this machine's hardware publishes/)).toBeVisible();
  await expect(component.getByText(/temperature headroom is at or below 5 °C/)).toBeVisible();
});

test("keeps health evaluation separate from notification delivery", async ({ mount }) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await expect(
    component.getByText(/Offline,\s+unauthorized and degraded states are still reported/),
  ).toBeVisible();
  await expect(component.getByText(/turning them off does not change this machine/)).toBeVisible();
});

test("edits a rule against the revision it loaded and reports it applied", async ({
  mount,
  page,
}) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await component.getByRole("button", { name: "Edit disk-capacity-warning" }).click();
  await component.getByLabel(/^Threshold, at or above/).fill("92");
  await component.getByLabel("Consecutive samples").fill("5");
  await expect(component.getByText(/nominally 10 s at one sample every 2 s/)).toBeVisible();
  await component.getByRole("button", { name: "Save rule" }).click();
  await expect(component.getByText("Saved and applied to disk-capacity-warning.")).toBeVisible();
  await expect(
    component.getByText(/at or above 92 % for 5 samples \(nominally 10 s\)/),
  ).toBeVisible();
  const sent = (await calls(page)) as { method: string; args: { expectedRevision: string }[] }[];
  const edit = sent.find((call) => call.method === "setRule");
  expect(edit?.args[0].expectedRevision).toBe("r1");
});

test("refuses invalid input before sending anything", async ({ mount, page }) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await component.getByRole("button", { name: "Edit disk-capacity-warning" }).click();
  const save = component.getByRole("button", { name: "Save rule" });
  for (const bad of ["", "abc", "Infinity", "NaN"]) {
    await component.getByLabel(/^Threshold, at or above/).fill(bad);
    await expect(save).toBeDisabled();
    await expect(component.getByRole("alert")).toContainText("finite number");
  }
  await component.getByLabel(/^Threshold, at or above/).fill("90");
  await component.getByLabel("Consecutive samples").fill("2.5");
  await expect(save).toBeDisabled();
  await expect(component.getByRole("alert")).toContainText("whole number");
  expect(
    ((await calls(page)) as { method: string }[]).some((call) => call.method === "setRule"),
  ).toBe(false);
});

test("a conflict keeps the user's edit and offers a reload", async ({ mount }) => {
  const component = await mount(<AlertsSettingsFixture scenario="conflict" />);
  await component.getByRole("button", { name: "Edit disk-capacity-warning" }).click();
  await component.getByLabel(/^Threshold, at or above/).fill("95");
  await component.getByRole("button", { name: "Save rule" }).click();
  await expect(component.getByText(/Not saved: these rules were changed elsewhere/)).toBeVisible();
  await expect(component.getByLabel(/^Threshold, at or above/)).toHaveValue("95");
  await component.getByRole("button", { name: "Reload rules" }).click();
  await expect(component.getByLabel(/^Threshold, at or above/)).toHaveCount(0);
});

test("a stored but unapplied change is shown as stored, not as success or rollback", async ({
  mount,
}) => {
  const component = await mount(<AlertsSettingsFixture scenario="saved_not_applied" />);
  await component.getByRole("button", { name: "Edit disk-capacity-warning" }).click();
  await component.getByLabel(/^Threshold, at or above/).fill("93");
  await component.getByRole("button", { name: "Save rule" }).click();
  await expect(component.getByText(/Saved, but the running daemon did not apply it/)).toBeVisible();
  await expect(component.getByText(/Restart the Rackio daemon/)).toBeVisible();
  await expect(component.getByText(/at or above 93 %/)).toBeVisible();
  await expect(component.getByText("Saved and applied")).toHaveCount(0);
});

test("an unanswered request is read back instead of reported as saved or failed", async ({
  mount,
}) => {
  const component = await mount(<AlertsSettingsFixture scenario="uncertain" />);
  await component.getByRole("button", { name: "Turn off disk-capacity-warning" }).click();
  await expect(component.getByText(/not known whether the change was stored/)).toBeVisible();
  await expect(
    component.getByRole("button", { name: "Turn on disk-capacity-warning" }),
  ).toBeVisible();
});

test("refusals, denial and an unreadable daemon each say what happened and show no invented rules", async ({
  mount,
}) => {
  const rejected = await mount(<AlertsSettingsFixture scenario="rejected" />);
  await rejected.getByRole("button", { name: "Turn off disk-capacity-warning" }).click();
  await expect(rejected.getByRole("alert")).toContainText("Not saved: threshold is out of range");
  await rejected.unmount();

  const denied = await mount(<AlertsSettingsFixture scenario="denied" />);
  await denied.getByRole("button", { name: "Turn off disk-capacity-warning" }).click();
  await expect(denied.getByRole("alert")).toContainText("access to the daemon was denied");
  await denied.unmount();

  const unreadable = await mount(<AlertsSettingsFixture scenario="load_failure" />);
  await expect(unreadable.getByRole("alert")).toContainText("Alert rules could not be read");
  await expect(unreadable.getByText("disk-capacity-warning")).toHaveCount(0);
  await expect(unreadable.getByRole("button", { name: "Try again" })).toBeVisible();
});

test("disables and re-enables a rule, and turns evaluation off, with the loaded revision", async ({
  mount,
  page,
}) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await component.getByRole("button", { name: "Turn on my-disk" }).click();
  await expect(component.getByText("my-disk is on.")).toBeVisible();
  await component.getByLabel("Evaluate health thresholds on this machine").uncheck();
  await expect(component.getByText("Threshold evaluation is off.")).toBeVisible();
  const sent = (await calls(page)) as { method: string; args: unknown[] }[];
  expect(sent.find((call) => call.method === "setRuleEnabled")?.args).toEqual([
    "my-disk",
    true,
    "r1",
  ]);
  // The second change is made from the revision the first one returned.
  expect(sent.find((call) => call.method === "setEvaluation")?.args).toEqual([false, "r2"]);
});

test("resetting everything previews its scope and needs confirmation", async ({ mount, page }) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await component.getByRole("button", { name: "Reset all changes…" }).click();
  const confirm = component.getByRole("group", { name: "Confirm reset" });
  await expect(confirm).toContainText("1 built-in rule returns to the shipped level");
  await expect(confirm).toContainText("1 custom rule is deleted (my-disk)");
  expect(
    ((await calls(page)) as { method: string }[]).some((call) => call.method === "reset"),
  ).toBe(false);
  await confirm.getByRole("button", { name: "Keep my rules" }).click();
  await expect(component.getByRole("button", { name: "Reset all changes…" })).toBeVisible();

  await component.getByRole("button", { name: "Reset all changes…" }).click();
  await component.getByRole("button", { name: "Confirm reset" }).click();
  await expect(component.getByText("All rule changes were reset.")).toBeVisible();
  await expect(component.getByText("my-disk")).toHaveCount(0);
  await expect(component.getByRole("button", { name: "Reset all changes…" })).toBeDisabled();
});

test("every control is reachable and operable from the keyboard", async ({ mount, page }) => {
  const component = await mount(<AlertsSettingsFixture scenario="ok" />);
  await component.getByLabel("Evaluate health thresholds on this machine").focus();
  await page.keyboard.press("Tab");
  await expect(component.getByRole("button", { name: "Edit disk-capacity-warning" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(component.getByLabel(/^Threshold, at or above/)).toBeVisible();
});

test("captures the editor with a stored-but-unapplied change and an invalid draft", async ({
  mount,
  page,
}) => {
  await page.setViewportSize({ width: 820, height: 1100 });
  const component = await mount(<AlertsSettingsFixture scenario="saved_not_applied" />);
  await component.getByRole("button", { name: "Edit disk-capacity-warning" }).click();
  await component.getByLabel(/^Threshold, at or above/).fill("93");
  await component.getByRole("button", { name: "Save rule" }).click();
  await component.getByRole("button", { name: "Edit cpu-saturation-warning" }).click();
  await component.getByLabel("Consecutive samples").fill("x");
  await page.screenshot({ path: "../../output/playwright/alerts-settings.png", fullPage: true });
});
