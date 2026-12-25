# Agent workflow

- When making changes, commit and push them to GitHub unless the user explicitly asks not to. After every push, wait for the GitHub Actions workflow for the pushed commit to finish successfully.
- Do not report the work as complete while required CI jobs are pending or failing.
- If CI fails, inspect the failed job and step logs, reproduce the failure locally when possible, fix the cause, and push a follow-up commit.
- Re-check the new workflow run after each fix and continue until the required quality, PWA, deployment, and relevant platform jobs pass.
- Treat a skipped job, an ignored test, and a successful test as different states; explain any intentional skips or opt-in network tests explicitly.

## Configuration and update compatibility

- Every configuration-file schema change MUST include an explicit versioned migration in `crates/xo-config` consumed by `xo update`, or a manual-action blocker explaining the exact file, fields, required values, example, and validation command. Never merely bump a schema number or silently reset configuration.
- Include historical config fixtures, source/comment preservation, idempotence, skipped-release paths, manual-blocker tests, and release documentation. Keep previously supported schema inventories and migration chains covered by required CI tests.
- Keymaps, plugin manifests, and replicated workspace behavior are distinct formats. Any schema change to them requires its own migration/manual-action contract; never rewrite replicated state as a local config migration.
- A persistent-state format change must explicitly review/bump the updater state epoch (`crates/xo/src/update/release.rs`). Do not claim automatic rollback is safe after an incompatible/irreversible state change. See `docs/updating.md`.
