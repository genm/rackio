# Contributing to Rackio

Rackio is preparing for its first public release. Contributions are welcome,
but an implementation is not release-ready until the required cross-platform,
network, security, and operational evidence has been reviewed.

Review here is strict about evidence and never about the contributor. That
expectation runs both ways and is written down in
[`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md), which applies to every issue, pull
request and review in this repository.

## Before opening an issue

Do not disclose vulnerabilities, endpoint private keys, pairing bundles, live
metric payloads, or routable addresses in a public issue. Follow
[`SECURITY.md`](SECURITY.md) for private reporting.

Search existing issues before opening a bug report or feature proposal. Use the
provided issue forms so that the environment, observed behavior, and acceptance
criteria are explicit.

## Sources of truth

Each kind of state has one owner:

| Information | Authoritative location |
| --- | --- |
| Executable work and discussion | GitHub Issues |
| First-release gate status | [`docs/release-checklist.md`](docs/release-checklist.md) |
| Release work scope and required evidence | [`docs/backlog.md`](docs/backlog.md) |
| Release approval, authority, and artifact locations | [`docs/release-governance.md`](docs/release-governance.md) |
| Project decisions, maintainers, and succession | [`GOVERNANCE.md`](GOVERNANCE.md) |
| Bug, question, feature, and security routing | [`SUPPORT.md`](SUPPORT.md) |
| Priorities and current workflow state | GitHub Project |
| Time-bounded release target | GitHub Milestone |
| Label names and meanings | [`.github/labels.json`](.github/labels.json) |

Closing an issue does not automatically satisfy a release gate. Update the
release checklist only after the evidence linked from the issue has been
reviewed. The Project must reflect issue state rather than introducing another
set of task checkboxes.

## Issue lifecycle

1. Triage the issue with one `type:*` label, the relevant `area:*` and
   `platform:*` labels, and a priority when known.
2. Add accepted first-release work to the `0.1.0-rc1` milestone.
3. Track workflow state in the Project as `Backlog`, `Ready`, `In progress`,
   `In review`, `Blocked`, or `Done`.
4. Link pull requests with `Closes #<issue>` for complete work or
   `Refs #<issue>` for partial work.
5. Attach machine-readable results, screenshots, signatures, or other required
   evidence before closing release issues.

Use `status:blocked` only when the issue names the missing authority, hardware,
upstream change, or dependency. Use `status:needs-evidence` when implementation
exists but the release evidence is incomplete.

## Contribution terms and provenance

Unless a file states otherwise, contributions are accepted under Rackio's
outbound `MIT OR Apache-2.0` license. By submitting a contribution, you represent
that you have the right to provide it on those terms. Identify copied, adapted,
generated, or third-party material and preserve its provenance and required
notices; do not submit employer, client, or other confidential material.

AI-assisted contributions are allowed, but the human contributor remains
responsible for every submitted line and for the same authorship, licensing,
security, and test representations as any other contribution. Disclose material
AI assistance in the pull request, review the output for copied or
license-incompatible material, and never provide repository secrets or private
security reports to an unapproved tool. Unreviewed bulk-generated changes are
not accepted.

## Development

Install the pinned toolchain and dependencies:

```sh
mise trust mise.toml
mise run bootstrap
```

Run the full local quality gate:

```sh
mise run check
```

Development setup, platform prerequisites, and targeted commands are documented
in [`docs/development.md`](docs/development.md).

## Pull requests

- Keep one coherent behavior or operational outcome per pull request.
- Add or update tests for behavior changes. Exercise a realistic failure,
  invalid-input, permission-denied, or degraded path as well as the happy path.
- Preserve the fail-closed identity, authorization, protocol, and installer
  boundaries.
- Include screenshots for visible desktop changes.
- Update owning documentation when a contract, command, or runbook changes.
- Use English Conventional Commit messages without generated-by trailers.

Repository decision and escalation authority is defined in
[`GOVERNANCE.md`](GOVERNANCE.md). Current support capacity and reporting routes
are defined in [`SUPPORT.md`](SUPPORT.md); neither an accepted contribution nor
an evaluation pre-release creates a support commitment.

The default branch accepts changes only after required CI, Security and CodeQL
checks pass. A green local run is useful evidence but does not replace platform
or network checks that require another environment.

### Before squashing a pull request

Pull-request CI checks the commits on the source branch. GitHub can assemble
a different message when squashing, so green pull-request CI does not validate
the exact final subject and body. Preview the complete message in the squash
dialog, put its subject and body in a text file, then check the final text
from the repository root before merging:

~~~sh
pnpm commitlint --verbose < /path/to/squash-message.txt
~~~

Use a Conventional Commits subject, a blank line, and explanatory prose
wrapped at no more than 100 characters per line. Put issue references and
other trailers at the end, after a blank line. Prose below the first trailer
can be interpreted as a footer. For example:

~~~text
fix(core): restore a stable clock sample

Use the independent system clock to verify the returned timestamp.
Retain the existing monotonic-time boundary.

Refs: #123
~~~

If the preflight fails, edit the prospective message in the merge dialog and
validate it again; do not skip or relax Commitlint. The push job remains the
final check of what actually landed.

The monitored manifests, version-update schedules and pull-request grouping are
owned by [`.github/dependabot.yml`](.github/dependabot.yml). Eligible Cargo and
npm security patch/minor updates and routine patch updates may enable GitHub's
native auto-merge after their metadata and unmodified bot ownership are
verified. GitHub Actions, Docker, and dependencies that own Rackio's P2P,
identity, desktop shell or Windows authorization boundaries always stay open
for manual review. Auto-merge does not bypass the protected branch: the branch
must be current, every required check must pass, and review conversations must
be resolved. Major updates, routine minor updates, maintainer-modified branches,
and unrecognized metadata also remain manual. The executable policy is
[`scripts/dependabot-automerge-policy.mjs`](scripts/dependabot-automerge-policy.mjs).

Renovate covers only the pins Dependabot cannot read, as configured in
[`renovate.json`](renovate.json): tools in `mise.toml` and in workflow inputs,
the NAT lab images, the pnpm version and the pnpm overrides. They arrive weekly
in one grouped pull request, which always needs manual review. A Rust release is
upgraded by hand. An update to actionlint or Gitleaks also needs the version and
checksum in the workflow; the CI wiring test fails until they match `mise.toml`.

Mutation testing, fuzzing and link checking run on a schedule instead, in the
`Deep verification` workflow. They do not gate a merge, but a failure there is a
real gap in the evidence this repository claims to have — see
[`docs/development.md`](docs/development.md) for how to reproduce one locally.
