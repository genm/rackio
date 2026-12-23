import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { load } from "js-yaml";
import { parse } from "smol-toml";

const WORKFLOW_DIRECTORY = resolve(".github/workflows");

function workflowSteps() {
  return readdirSync(WORKFLOW_DIRECTORY)
    .filter((name) => /\.ya?ml$/.test(name))
    .flatMap((name) => {
      const workflow = load(readFileSync(resolve(WORKFLOW_DIRECTORY, name), "utf8"));
      return Object.entries(workflow.jobs ?? {}).flatMap(([jobId, job]) =>
        (job.steps ?? []).map((step) => ({ workflow: name, jobId, step })),
      );
    });
}

// Every shell line CI runs, folded the way the runner sees it.
function workflowCommandLines() {
  return workflowSteps()
    .filter(({ step }) => typeof step.run === "string")
    .flatMap(({ step }) => step.run.split("\n"))
    .map((line) => line.trim())
    .filter(Boolean);
}

const packageScripts = JSON.parse(readFileSync(resolve("package.json"), "utf8")).scripts;

// A pnpm script counts as run by CI when a workflow line invokes it, directly
// or through another script that CI runs.
function pnpmScriptsRunByCi(lines) {
  const reached = new Set();
  const visit = (command) => {
    for (const match of command.matchAll(/\bpnpm (?:run )?([\w:-]+)/g)) {
      const name = match[1];
      if (packageScripts[name] && !reached.has(name)) {
        reached.add(name);
        visit(packageScripts[name]);
      }
    }
  };
  lines.forEach(visit);
  return reached;
}

test("every local quality-gate command also runs in hosted CI", () => {
  // `mise run check` is the documented pre-handoff gate. A command that only
  // runs there can rot in CI unnoticed, as the desktop updater suite did.
  const localGate = parse(readFileSync(resolve("mise.toml"), "utf8")).tasks.check.run;
  const lines = new Set(workflowCommandLines());
  const missing = localGate.filter((command) => !lines.has(command));
  assert.deepEqual(missing, [], "add these to a workflow step, or drop them from tasks.check");
});

test("every Node test suite under scripts/ is reached by a CI-run pnpm script", () => {
  const reached = pnpmScriptsRunByCi(workflowCommandLines());
  const covered = new Set(
    [...reached].flatMap(
      (name) => packageScripts[name].match(/scripts\/[\w.-]+\.test\.mjs/g) ?? [],
    ),
  );
  const suites = readdirSync(resolve("scripts"))
    .filter((name) => name.endsWith(".test.mjs"))
    .map((name) => `scripts/${name}`);
  assert.ok(suites.length > 0);
  assert.deepEqual(
    suites.filter((suite) => !covered.has(suite)),
    [],
    "register these suites in a package.json script that a workflow runs",
  );
});

test("the wiring checks see the updater suite only through its CI step", () => {
  // Guards the guard: the updater suite is wired by exactly one CI step, so a
  // helper that stopped reading workflows would fail here rather than pass.
  const lines = workflowCommandLines();
  assert.ok(lines.includes("pnpm test:desktop-updater"));
  assert.ok(pnpmScriptsRunByCi(lines).has("test:desktop-updater"));
  assert.equal(
    pnpmScriptsRunByCi(lines.filter((line) => line !== "pnpm test:desktop-updater")).has(
      "test:desktop-updater",
    ),
    false,
  );
});

test("the Windows GNU gate keeps its full cross-compilation scope in one Clippy pass", () => {
  const ci = load(readFileSync(resolve(WORKFLOW_DIRECTORY, "ci.yml"), "utf8"));
  const commands = ci.jobs["rust-windows-cross-check"].steps
    .filter((step) => typeof step.run === "string" && /\bcargo\b/.test(step.run))
    .map((step) => step.run.replace(/\s+/g, " ").trim());
  const clippy = commands.filter((command) => command.startsWith("cargo clippy "));

  assert.equal(clippy.length, 1, JSON.stringify(commands));
  const [command] = clippy;
  const [cargoArgs, lintArgs = ""] = command.split(" -- ");
  for (const flag of ["--target x86_64-pc-windows-gnu", "--all-targets", "--all-features"]) {
    assert.ok(cargoArgs.includes(flag), flag);
  }
  for (const crate of [
    "rackio-windows-ipc",
    "rackio-core",
    "rackio-protocol",
    "rackio-iroh",
    "rackio-agent",
  ]) {
    assert.match(cargoArgs, new RegExp(`(?:^| )-p ${crate}(?: |$)`), crate);
  }
  assert.match(lintArgs, /(?:^| )-D warnings(?: |$)/);
  // A standalone `cargo check` of the same scope is subsumed by the pass above.
  assert.deepEqual(
    commands.filter((command) => command.startsWith("cargo check ")),
    [],
  );
});

test("pull requests restore caches but only main saves them", () => {
  // Pull-request caches are unreadable from other branches, and they evict the
  // main caches every pull request depends on once the 10 GB limit is reached.
  const mainOnly = /github\.ref == 'refs\/heads\/main'/;
  const steps = workflowSteps().filter(({ workflow }) =>
    ["ci.yml", "security.yml", "codeql.yml"].includes(workflow),
  );
  const uses = (action) => steps.filter(({ step }) => step.uses?.startsWith(`${action}@`));

  assert.deepEqual(uses("actions/cache"), [], "use actions/cache/restore plus a main-only save");
  const rustCaches = uses("Swatinem/rust-cache");
  const saves = uses("actions/cache/save");
  assert.ok(rustCaches.length > 0 && saves.length > 0);
  for (const { workflow, jobId, step } of rustCaches) {
    assert.match(String(step.with["save-if"]), mainOnly, `${workflow}/${jobId}`);
  }
  for (const { workflow, jobId, step } of saves) {
    assert.match(String(step.if), mainOnly, `${workflow}/${jobId}`);
  }
});

// Tool versions stated in workflows, as [mise tool name suffix, version, place].
function workflowToolPins() {
  const pins = [];
  for (const { workflow, jobId, step } of workflowSteps()) {
    const place = `${workflow}/${jobId}`;
    if (step.uses?.startsWith("taiki-e/install-action@")) {
      for (const tool of step.with.tool.split(",")) pins.push([...tool.trim().split("@"), place]);
    }
    if (step.uses?.startsWith("aquasecurity/trivy-action@")) {
      pins.push(["trivy", step.with.version.replace(/^v/, ""), place]);
    }
    if (step.uses?.startsWith("actions/setup-node@")) {
      pins.push(["node", String(step.with["node-version"]), place]);
    }
    for (const [key, value] of Object.entries(step.env ?? {})) {
      const name = key.match(/^(ACTIONLINT|GITLEAKS)_VERSION$/)?.[1];
      if (name) pins.push([name.toLowerCase(), String(value), place]);
    }
  }
  return pins;
}

function pinDrift(pins, tools) {
  const local = new Map(
    Object.entries(tools).map(([name, value]) => [
      name.split(/[:/]/).at(-1),
      typeof value === "string" ? value : value.version,
    ]),
  );
  return pins
    .filter(([name, version]) => local.get(name) !== version)
    .map(([name, version, place]) => `${place}: ${name} ${version}, mise.toml ${local.get(name)}`);
}

test("tools pinned in workflows match the versions in mise.toml", () => {
  // Otherwise `mise run check` and hosted CI judge a change with different tools.
  const { tools } = parse(readFileSync(resolve("mise.toml"), "utf8"));
  const pins = workflowToolPins();
  const seen = new Set(pins.map(([name]) => name));
  for (const name of ["actionlint", "gitleaks", "trivy", "node", "zizmor", "cargo-nextest"]) {
    assert.ok(seen.has(name), `${name} is no longer read from the workflows`);
  }
  assert.deepEqual(pinDrift(pins, tools), []);
  assert.equal(pinDrift(pins, { ...tools, trivy: "0.0.0" }).length, 2);
});

test("Dependabot and Renovate own separate updates", () => {
  const renovate = JSON.parse(readFileSync(resolve("renovate.json"), "utf8"));
  assert.ok(!renovate.enabledManagers.includes("cargo"));
  const installAction = load(readFileSync(resolve(".github/dependabot.yml"), "utf8"))
    .updates.find((update) => update["package-ecosystem"] === "github-actions")
    .ignore.find((entry) => entry["dependency-name"] === "taiki-e/install-action");
  // Without explicit update types the rule would also silence security updates.
  assert.deepEqual(installAction?.["update-types"], [
    "version-update:semver-major",
    "version-update:semver-minor",
    "version-update:semver-patch",
  ]);
});
