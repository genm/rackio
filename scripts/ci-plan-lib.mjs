import { TextDecoder } from "node:util";

const pathDecoder = new TextDecoder("utf-8", { fatal: true });

const GLOBAL_PATHS = [
  /^\.github\/workflows\//,
  /^mise\.toml$/,
  /^scripts\/ci-plan(?:-lib)?\.mjs$/,
  /^scripts\/ci-plan(?:-security)?\.test\.mjs$/,
  /^scripts\/reject-matches(?:\.sh|\.test\.mjs)$/,
];

const CROSS_PLATFORM_RUST_PATHS = [
  /^Cargo\.(?:toml|lock)$/,
  /^rust-toolchain\.toml$/,
  // `cargo nextest run --workspace` reads this on every Rust runner.
  /^\.config\/nextest\.toml$/,
  /^(?:apps\/agent|crates|proto)\//,
  /^apps\/desktop\/src-tauri\//,
  /^packaging\/(?!linux\/|macos\/|windows\/|.*\.md$)/,
];

const LINUX_RUST_PATHS = [
  // The GTK3 GLib backport is compiled only by the Linux desktop dependency graph.
  /^vendor\/glib-0\.18\.5\//,
  /^install\.sh$/,
  /^packaging\/linux\/(?!.*\.md$)/,
  /^scripts\/(?:benchmark-agent-resources|shell-assert|test-two-daemon-cleanup|test-two-daemon-pairing|test-two-daemon-address-change|check-release-binary-cloud-independence)\.sh$/,
  // The fuzz crate is type-checked only on the Linux leg, so a change to it
  // must reach that leg without pulling in the macOS and Windows runners.
  /^fuzz\/(?!corpus\/)/,
];

// One installer serves Linux and macOS, so a change to it has to reach both legs.
const MACOS_RUST_PATHS = [/^install\.sh$/, /^packaging\/macos\/(?!.*\.md$)/];

const WINDOWS_RUST_PATHS = [
  /^packaging\/windows\/(?!.*\.md$)/,
  // The Windows leg runs the named-pipe smoke test and syntax-checks the
  // benchmark counterpart; both are read nowhere else in CI.
  /^scripts\/(?:test-windows-named-pipe|benchmark-agent-resources)\.ps1$/,
];

const FRONTEND_PATHS = [
  /^(?:package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|commitlint\.config\.mjs)$/,
  /^apps\/desktop\/(?!src-tauri\/)/,
  /^apps\/desktop\/src-tauri\/(?:capabilities\/.*|tauri\.conf)\.json$/,
  /^scripts\/.*\.mjs$/,
  // The wiring tests check that the two dependency bots own separate updates.
  /^(?:renovate\.json|\.github\/dependabot\.yml)$/,
];

const SECURITY_POLICY_PATHS = [
  /^\.github\/dependabot\.yml$/,
  /^(?:Cargo\.(?:toml|lock)|deny\.toml|rust-toolchain\.toml)$/,
  // fuzz is a separate Cargo workspace with its own lockfile and Dependabot
  // updates. Its existing cargo-deny check must run when that workspace changes.
  /^fuzz\/(?!corpus\/)/,
  /^(?:package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml)$/,
  /^THIRDPARTY(?:-JAVASCRIPT)?\.html$/,
  /^(?:apps\/agent|crates|proto)\//,
  /^(?:packaging|relay-package)\/(?!.*\.md$)/,
  /^install\.sh$/,
  /^apps\/desktop\/(?:package\.json|src-tauri\/)/,
  /^vendor\/glib-0\.18\.5\//,
  /^scripts\/generate-(?:javascript-licenses|third-party-licenses)\.(?:mjs|sh)$/,
  // Inputs of the Rust notice generator: the cargo-about template and the
  // deny.toml -> cargo-about policy translation with its regression tests.
  /^about\.hbs$/,
  /^scripts\/cargo-about-config(?:\.test)?\.mjs$/,
];

const SECURITY_SOURCE_PATHS = [/^(?:apps|crates)\//, /^vendor\/glib-0\.18\.5\/src\//];

// CodeQL builds a whole-program database per language, so these sets answer
// "does this change contain any of that language's source at all", not "which
// files should be analysed" — a CodeQL database is never partial. They are
// deliberately narrower than the Rust and frontend gates above, which also own
// shell installers and packaging metadata that hold no CodeQL-analysable source.
const CODEQL_RUST_PATHS = [
  /^Cargo\.(?:toml|lock)$/,
  /^rust-toolchain\.toml$/,
  /^(?:apps\/agent|crates|proto)\//,
  /^apps\/desktop\/src-tauri\//,
  /^fuzz\/(?!corpus\/)/,
  /^vendor\/glib-0\.18\.5\/src\//,
];

const CODEQL_JAVASCRIPT_PATHS = [
  /^(?:package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|commitlint\.config\.mjs)$/,
  /^apps\/desktop\/(?!src-tauri\/)/,
  /^scripts\/.*\.mjs$/,
];

// The `actions` CodeQL language analyses workflow and composite-action
// definitions themselves, so everything under .github/ is in scope for it.
const CODEQL_ACTIONS_PATHS = [/^\.github\//];

function matchesAny(path, patterns) {
  return patterns.some((pattern) => pattern.test(path));
}

export function parseChangedFiles(output) {
  const decoded = pathDecoder.decode(output);
  if (decoded.length === 0) {
    return [];
  }
  if (!decoded.endsWith("\0")) {
    throw new Error("git diff path output is missing its NUL terminator");
  }
  return decoded.slice(0, -1).split("\0");
}

export function fullPlan(reason) {
  return {
    full_run: true,
    rust: true,
    rust_linux: true,
    rust_macos: true,
    rust_windows: true,
    frontend: true,
    security_policy: true,
    security_source: true,
    codeql_actions: true,
    codeql_javascript: true,
    codeql_rust: true,
    reason,
  };
}

export function classifyChangedFiles(files) {
  // CI routing changes own the selector, so they deliberately exercise every gate.
  if (files.some((path) => matchesAny(path, GLOBAL_PATHS))) {
    return fullPlan("global_ci_change");
  }

  const crossPlatformRust = files.some((path) => matchesAny(path, CROSS_PLATFORM_RUST_PATHS));
  const rustLinux = crossPlatformRust || files.some((path) => matchesAny(path, LINUX_RUST_PATHS));
  const rustMacos = crossPlatformRust || files.some((path) => matchesAny(path, MACOS_RUST_PATHS));
  const rustWindows =
    crossPlatformRust || files.some((path) => matchesAny(path, WINDOWS_RUST_PATHS));

  return {
    full_run: false,
    rust: rustLinux || rustMacos || rustWindows,
    rust_linux: rustLinux,
    rust_macos: rustMacos,
    rust_windows: rustWindows,
    frontend: files.some((path) => matchesAny(path, FRONTEND_PATHS)),
    security_policy: files.some((path) => matchesAny(path, SECURITY_POLICY_PATHS)),
    security_source: files.some((path) => matchesAny(path, SECURITY_SOURCE_PATHS)),
    codeql_actions: files.some((path) => matchesAny(path, CODEQL_ACTIONS_PATHS)),
    codeql_javascript: files.some((path) => matchesAny(path, CODEQL_JAVASCRIPT_PATHS)),
    codeql_rust: files.some((path) => matchesAny(path, CODEQL_RUST_PATHS)),
    reason: files.length === 0 ? "no_changes" : "affected",
  };
}

export function planForEvent({ eventName, eventAction, files = [] }) {
  if (eventName === "schedule") {
    return fullPlan("scheduled_full_run");
  }

  if (eventName === "pull_request") {
    // GitHub supplies comparable base/head SHAs for every supported PR
    // transition, so lifecycle events can use the same affected plan as pushes.
    if (!["opened", "ready_for_review", "reopened", "synchronize"].includes(eventAction)) {
      return fullPlan("unknown_pull_request_action");
    }
  } else if (eventName !== "push") {
    return fullPlan("unknown_event");
  }

  return classifyChangedFiles(files);
}
