import { useCallback, useEffect, useState } from "react";

export const SETTINGS_SECTIONS = ["general", "machines", "alerts", "network", "advanced"] as const;
export type SettingsSection = (typeof SETTINGS_SECTIONS)[number];

export type View = { kind: "dashboard" } | { kind: "settings"; section: SettingsSection };

export const DASHBOARD: View = { kind: "dashboard" };

/** The section a bare `#/settings` opens: the first one in the navigation. */
export const DEFAULT_SECTION: SettingsSection = "general";

const isSection = (value: string): value is SettingsSection =>
  (SETTINGS_SECTIONS as readonly string[]).includes(value);

/**
 * Read the view a location hash names. Routes are addressed by stable section
 * names, never by an index or a display name, so a native menu event or a
 * bookmark opens the same page whatever else changed.
 *
 * Anything unrecognised opens the dashboard: an unknown route must not strand
 * the window on a blank page.
 */
export function parseHash(hash: string): View {
  const parts = hash.replace(/^#\/?/, "").split("/").filter(Boolean);
  if (parts[0] !== "settings") return DASHBOARD;
  if (parts.length === 1) return { kind: "settings", section: DEFAULT_SECTION };
  if (parts.length === 2 && isSection(parts[1])) return { kind: "settings", section: parts[1] };
  return DASHBOARD;
}

export function hashFor(view: View): string {
  return view.kind === "dashboard" ? "#/" : `#/settings/${view.section}`;
}

/**
 * The current view, kept in the location hash. Navigating changes only what is
 * rendered: the component that owns monitoring and notifications stays mounted.
 */
export function useView(): [View, (view: View) => void] {
  const [view, setView] = useState<View>(() => parseHash(window.location.hash));
  useEffect(() => {
    const onChange = () => setView(parseHash(window.location.hash));
    window.addEventListener("hashchange", onChange);
    return () => window.removeEventListener("hashchange", onChange);
  }, []);
  const navigate = useCallback((next: View) => {
    window.location.hash = hashFor(next);
  }, []);
  return [view, navigate];
}
