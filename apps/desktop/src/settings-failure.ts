import type { SettingsFailure } from "./types";

/** What a form should offer after a settings request fails. */
export type SettingsRecovery =
  | "fix_input" // nothing was stored; correct the value and save again
  | "reload_and_reapply" // a newer change exists; reload, then re-apply the edit
  | "restart_daemon" // stored, but the running daemon does not have it
  | "read_back" // outcome unknown; read the settings before saving or retrying
  | "retry_later" // the daemon was not reached; nothing was sent
  | "check_access"; // the operating system denied access to the daemon

export interface SettingsFailureView {
  state: SettingsFailure["state"];
  recovery: SettingsRecovery;
  /** Whether the stored settings may now differ from what the form showed. */
  mayHaveChanged: boolean;
  message: string;
}

const KNOWN_STATES: readonly SettingsFailure["state"][] = [
  "conflict",
  "saved_not_applied",
  "rejected",
  "denied",
  "unavailable",
  "uncertain",
];

/** Narrow an unknown rejection from a settings command to a `SettingsFailure`. */
export function asSettingsFailure(error: unknown): SettingsFailure | null {
  if (typeof error !== "object" || error === null) return null;
  const candidate = error as { state?: unknown; message?: unknown };
  if (typeof candidate.message !== "string") return null;
  return KNOWN_STATES.includes(candidate.state as SettingsFailure["state"])
    ? (error as SettingsFailure)
    : null;
}

/**
 * Map a failure to the one recovery it allows. A failure that is not a known
 * settings state is treated as uncertain rather than as "nothing happened":
 * claiming a rollback that did not occur is the worse mistake.
 */
export function describeSettingsFailure(error: unknown): SettingsFailureView {
  const failure = asSettingsFailure(error);
  if (failure === null) {
    return {
      state: "uncertain",
      recovery: "read_back",
      mayHaveChanged: true,
      message: error instanceof Error ? error.message : String(error),
    };
  }
  switch (failure.state) {
    case "conflict":
      return view(failure, "reload_and_reapply", true);
    case "saved_not_applied":
      return view(failure, "restart_daemon", true);
    case "uncertain":
      return view(failure, "read_back", true);
    case "denied":
      return view(failure, "check_access", false);
    case "unavailable":
      return view(failure, "retry_later", false);
    case "rejected":
      return view(failure, "fix_input", false);
  }
}

function view(
  failure: SettingsFailure,
  recovery: SettingsRecovery,
  mayHaveChanged: boolean,
): SettingsFailureView {
  return { state: failure.state, recovery, mayHaveChanged, message: failure.message };
}
