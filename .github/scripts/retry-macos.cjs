const MAX_RETRIES = 3;
const ACQUISITION_FAILURE =
  'The job was not acquired by Runner of type hosted even after multiple attempts';

module.exports = async function retryMacos({ github, context, core }) {
  const run = context.payload.workflow_run;
  // Four total attempts: the original plus three retries. Manual reruns also
  // consume this budget. Do not retry intentionally cancelled workflows.
  if (
    run.status !== 'completed' ||
    run.conclusion !== 'failure' ||
    !Number.isInteger(run.run_attempt) ||
    run.run_attempt < 1 ||
    run.run_attempt > MAX_RETRIES
  ) {
    core.info('No retry: workflow succeeded, was cancelled, or exhausted its retry budget.');
    return;
  }

  const repo = context.repo;
  const { data: current } = await github.rest.actions.getWorkflowRun({
    ...repo,
    run_id: run.id,
  });
  // A delayed/duplicate completion event must not retry a newer attempt.
  if (current.run_attempt !== run.run_attempt || current.status !== 'completed') {
    core.info('No retry: a newer attempt has already started.');
    return;
  }

  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    ...repo,
    run_id: run.id,
    filter: 'latest',
    per_page: 100,
  });
  for (const job of jobs) {
    if (
      job.name !== 'Binaries (aarch64-apple-darwin)' ||
      job.conclusion !== 'cancelled' ||
      job.runner_id !== 0 ||
      job.runner_name ||
      !Array.isArray(job.steps) ||
      job.steps.length !== 0 ||
      !job.labels?.some((label) => label.startsWith('macos-'))
    ) {
      continue;
    }

    const annotations = await github.paginate(github.rest.checks.listAnnotations, {
      ...repo,
      check_run_id: Number(new URL(job.check_run_url).pathname.split('/').pop()),
      per_page: 100,
    });
    if (!annotations.some((annotation) =>
      annotation.annotation_level === 'failure' &&
      annotation.message === ACQUISITION_FAILURE
    )) {
      continue;
    }

    // Retry this job and its dependents, not the successful platforms or real
    // build/test failures. GitHub retains the original release version output.
    await github.rest.actions.reRunJobForWorkflowRun({ ...repo, job_id: job.id });
    core.info(`Requested macOS retry ${run.run_attempt}/${MAX_RETRIES} for run ${run.id}.`);
  }
};
