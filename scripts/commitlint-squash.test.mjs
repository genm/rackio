import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const cli = fileURLToPath(new URL("../node_modules/@commitlint/cli/cli.js", import.meta.url));
const header = "test(core): cover clock sampling";
const bodyLines = [
  "Keep the explanation readable before the issue reference so the squash",
  "commit has a valid Conventional Commits body.",
];
const paragraph = bodyLines.join(" ");

function lint(message) {
  return spawnSync(process.execPath, [cli, "--verbose"], {
    cwd: repo,
    input: message.join("\n"),
    encoding: "utf8",
  });
}

test("real commitlint rejects prose longer than the limit after a squash trailer", () => {
  assert.ok(paragraph.length > 100);
  const result = lint([header, "", "Refs: #367", "", paragraph, ""]);
  assert.ifError(result.error);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stdout + result.stderr, /footer-max-line-length/u);
});

test("real commitlint accepts the same explanation wrapped as body prose before the trailer", () => {
  const result = lint([header, "", ...bodyLines, "", "Refs: #367", ""]);
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
});
