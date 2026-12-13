import { describe, expect, it } from "vitest";

import { asSettingsFailure, describeSettingsFailure } from "./settings-failure";

describe("describeSettingsFailure", () => {
  it("keeps every failure state on its own recovery path", () => {
    const cases = [
      [{ state: "conflict", message: "m", currentRevision: "r2" }, "reload_and_reapply", true],
      [{ state: "saved_not_applied", message: "m", revision: "r3" }, "restart_daemon", true],
      [{ state: "uncertain", message: "m" }, "read_back", true],
      [{ state: "rejected", message: "m" }, "fix_input", false],
      [{ state: "unavailable", message: "m" }, "retry_later", false],
      [{ state: "denied", message: "m" }, "check_access", false],
    ] as const;
    for (const [failure, recovery, mayHaveChanged] of cases) {
      const described = describeSettingsFailure(failure);
      expect(described.state).toBe(failure.state);
      expect(described.recovery).toBe(recovery);
      expect(described.mayHaveChanged).toBe(mayHaveChanged);
    }
  });

  it("never reports an unrecognised failure as a clean rollback", () => {
    for (const unknown of [
      "boom",
      new Error("ipc down"),
      { state: "mystery", message: "m" },
      null,
    ]) {
      const described = describeSettingsFailure(unknown);
      expect(described.recovery).toBe("read_back");
      expect(described.mayHaveChanged).toBe(true);
    }
  });

  it("only accepts objects that carry a known state and a message", () => {
    expect(asSettingsFailure({ state: "conflict" })).toBeNull();
    expect(asSettingsFailure({ state: "rejected", message: "m" })).not.toBeNull();
  });
});
