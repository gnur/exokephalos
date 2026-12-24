const assert = require('node:assert/strict');
const { test } = require('node:test');
const retry = require('./retry-macos.cjs');

function fixture({ run = {}, job = {}, annotations, current = {} } = {}) {
  const requests = [];
  const workflow = {
    id: 123,
    status: 'completed',
    conclusion: 'failure',
    run_attempt: 1,
    ...run,
  };
  const jobs = [{
    id: 456,
    name: 'Binaries (aarch64-apple-darwin)',
    conclusion: 'cancelled',
    runner_id: 0,
    runner_name: '',
    steps: [],
    labels: ['macos-15'],
    check_run_url: 'https://api.github.com/repos/owner/repo/check-runs/789',
    ...job,
  }];
  const listJobs = () => {};
  const listAnnotations = () => {};
  return {
    requests,
    github: {
      rest: {
        actions: {
          getWorkflowRun: async () => ({ data: { ...workflow, ...current } }),
          listJobsForWorkflowRun: listJobs,
          reRunJobForWorkflowRun: async (request) => requests.push(request),
        },
        checks: { listAnnotations },
      },
      paginate: async (method, options) => {
        if (method === listJobs) {
          assert.equal(options.filter, 'latest');
          return jobs;
        }
        assert.equal(method, listAnnotations);
        assert.equal(options.check_run_id, 789);
        return annotations ?? [{
          annotation_level: 'failure',
          message: 'The job was not acquired by Runner of type hosted even after multiple attempts',
        }];
      },
    },
    context: { repo: { owner: 'owner', repo: 'repo' }, payload: { workflow_run: workflow } },
    core: { info: () => {} },
  };
}

for (const attempt of [1, 2, 3]) {
  test(`requests a focused retry after attempt ${attempt}`, async () => {
    const f = fixture({ run: { run_attempt: attempt } });
    await retry(f);
    assert.deepEqual(f.requests, [{ owner: 'owner', repo: 'repo', job_id: 456 }]);
  });
}

const noRetryCases = [
  ['retry budget exhausted', { run: { run_attempt: 4 } }],
  ['invalid attempt', { run: { run_attempt: 0 } }],
  ['successful workflow', { run: { conclusion: 'success' } }],
  ['user-cancelled workflow', { run: { conclusion: 'cancelled' } }],
  ['workflow still running', { run: { status: 'in_progress' } }],
  ['newer attempt', { current: { run_attempt: 2 } }],
  ['attempt already restarting', { current: { status: 'queued' } }],
  ['compilation failure', { job: { conclusion: 'failure', runner_id: 123 } }],
  ['assigned runner', { job: { runner_id: 123 } }],
  ['named runner', { job: { runner_name: 'GitHub Actions' } }],
  ['executed steps', { job: { steps: [{ name: 'Checkout' }] } }],
  ['missing steps', { job: { steps: undefined } }],
  ['other platform', { job: { name: 'Binaries (x86_64-unknown-linux-gnu)' } }],
  ['self-hosted Mac', { job: { labels: ['self-hosted', 'macOS', 'ARM64'] } }],
  ['missing acquisition annotation', { annotations: [] }],
  ['unrelated cancellation', { annotations: [{ annotation_level: 'failure', message: 'Cancelled by user' }] }],
  ['capacity notice alone', { annotations: [{ annotation_level: 'notice', message: 'Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.' }] }],
];

for (const [name, options] of noRetryCases) {
  test(`does not retry: ${name}`, async () => {
    const f = fixture(options);
    await retry(f);
    assert.deepEqual(f.requests, []);
  });
}

test('API failures remain visible instead of reporting a successful retry', async () => {
  const f = fixture();
  f.github.rest.actions.reRunJobForWorkflowRun = async () => { throw new Error('API unavailable'); };
  await assert.rejects(retry(f), /API unavailable/);
});
