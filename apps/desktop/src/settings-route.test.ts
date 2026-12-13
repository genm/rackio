import { describe, expect, it } from "vitest";

import { DASHBOARD, SETTINGS_SECTIONS, hashFor, parseHash } from "./settings-route";

describe("parseHash", () => {
  it("opens the dashboard for an empty or root hash", () => {
    for (const hash of ["", "#", "#/", "/"]) expect(parseHash(hash)).toEqual(DASHBOARD);
  });

  it("opens the first section for a bare settings route", () => {
    expect(parseHash("#/settings")).toEqual({ kind: "settings", section: "general" });
    expect(parseHash("#/settings/")).toEqual({ kind: "settings", section: "general" });
  });

  it("opens each named section", () => {
    for (const section of SETTINGS_SECTIONS) {
      expect(parseHash(`#/settings/${section}`)).toEqual({ kind: "settings", section });
    }
  });

  it("falls back to the dashboard for anything it does not recognise", () => {
    for (const hash of [
      "#/settings/unknown",
      "#/settings/alerts/extra",
      "#/machines/1",
      "#/settings/__proto__",
      "#/Settings/alerts",
    ]) {
      expect(parseHash(hash)).toEqual(DASHBOARD);
    }
  });
});

describe("hashFor", () => {
  it("round-trips every view", () => {
    expect(parseHash(hashFor(DASHBOARD))).toEqual(DASHBOARD);
    for (const section of SETTINGS_SECTIONS) {
      const view = { kind: "settings", section } as const;
      expect(parseHash(hashFor(view))).toEqual(view);
    }
  });
});
