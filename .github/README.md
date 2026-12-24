# macOS runner recovery

The macOS binary job has a **10-minute execution timeout**. Other binary jobs
retain their 30-minute timeout. GitHub's separate hosted-runner acquisition
window (currently approximately 15 minutes) cannot be adjusted by this setting.

`retry-macos.yml` runs a Linux controller after each completed Build workflow.
It retries only the ARM64 macOS binary job when all of these are true:

- The workflow failed, rather than being deliberately cancelled.
- The job was cancelled without an assigned runner or any executed steps.
- Its check annotations explicitly report a hosted-runner acquisition failure.
- No newer workflow attempt has started, and the retry budget remains.

There are at most **three retries after the original attempt** (four total
attempts). Manual reruns consume the same attempt budget. Compilation failures,
test failures, execution timeouts, and unrelated cancellations are not retried.
The targeted rerun also resumes dependent release/container jobs; successful
prerequisites and their original release version are retained. Exhausting the
budget leaves the Build workflow failed, not silently successful.

The controller checks out only this repository's default branch, never code or
artifacts from the triggering run. This matters because `workflow_run` receives
write permissions even when the Build was triggered by an untrusted fork PR.

Run the policy tests with:

```sh
node --test .github/scripts/retry-macos.test.cjs
```

For native self-hosted builds of `aarch64-apple-darwin`, use an Apple Silicon Mac
running macOS, with GitHub Actions Runner, Xcode command-line tools, and Rust.
A Linux host can run the retry controller, but cannot natively execute the macOS
binaries used by the existing release-version checks. Do not expose a persistent
trusted Mac runner to untrusted pull requests.
