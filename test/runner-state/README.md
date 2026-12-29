# A runner's state from the last installed release

The install gate (the `install-gate` stage, `test/jobs/install-gate.sh`) copies the new runner bundle into a runner folder that
holds these files, with the hub's own copy code, and starts the copied `sleipnir serve` on it. The stage fails when
`serve` cannot read a file that the last release wrote. Then it starts the last release's `serve` on the folder that the
new one used, to prove the other direction: that bundle is the runner's installed one (the runner feature
`installed-bundle`). Without it the stage fails.

- `RELEASE`: the commit of the last installed release. `root/` was taken from a runner of that release.
- `root/`: the runner folder, trimmed (one register item of each kind, one ended attempt) and scrubbed. `@ROOT@` stands
  for the runner folder; the gate writes the real path in its place.
- At each install the manager's install step takes a new `root/` from a runner of the release it installs, scrubs it the
  same way, and moves `RELEASE` to that commit.
