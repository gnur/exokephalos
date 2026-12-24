import { expect, test, type BrowserContext, type Page } from '@playwright/test';

async function connect(page: Page, clientId: string) {
  await page.goto('/');
  const connect = page.getByRole('button', { name: 'Connect to workspace' });
  await expect(connect).toBeVisible();
  const input = page.getByLabel('Client ID');
  if (await input.isVisible()) await input.fill(clientId);
  await connect.click();
  await expect(page.getByRole('button', { name: 'New note' })).toBeVisible();
}

async function createNote(page: Page, title: string, body: string) {
  await page.getByRole('button', { name: 'New note' }).click();
  await page.getByRole('textbox', { name: 'Title', exact: true }).fill(title);
  await page.getByLabel('Frontmatter and Markdown').fill(`---\ntitle: ${title}\ntype: note\ntags: []\n---\n${body}`);
  await page.getByRole('button', { name: 'Save note' }).click();
  await expect(page.getByText(title, { exact: true })).toBeVisible();
}

async function wipe(context: BrowserContext) {
  await context.setOffline(false);
  await context.clearCookies();
}

test('uploads an image from the editor and serves the private preview', async ({ page, request }) => {
  const title = `Image ${Date.now()}`;
  const token = 'test-only-browser-token';
  await page.addInitScript((accessToken) => {
    localStorage.setItem('xo-oidc-tokens', JSON.stringify({ access_token: accessToken, expires_at: Date.now() + 3600_000 }));
  }, token);
  await page.route('**/.well-known/xo-configuration', (route) => route.fulfill({ json: {
    issuer: 'https://id.example.test', client_id: 'test', resource: 'xo', scopes: [],
  } }));
  await page.route('https://id.example.test/.well-known/openid-configuration', (route) => route.fulfill({ json: {
    authorization_endpoint: 'https://id.example.test/authorize', token_endpoint: 'https://id.example.test/token',
  } }));
  const privateRequests: string[] = [];
  page.on('request', (request) => {
    if (new URL(request.url()).pathname.startsWith('/api/assets')) {
      expect(request.url()).not.toContain(token);
      expect(request.headers().authorization).toBe(`Bearer ${token}`);
      privateRequests.push(request.method());
    }
  });
  await connect(page, 'image-uploader');
  const png = Buffer.from(await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    canvas.getContext('2d')!.fillRect(0, 0, 1, 1);
    return canvas.toDataURL('image/png').split(',')[1];
  }), 'base64');
  await page.getByRole('button', { name: 'New note' }).click();
  await page.getByRole('textbox', { name: 'Title', exact: true }).fill(title);
  await page.getByLabel('Frontmatter and Markdown').fill(`---\ntitle: ${title}\ntype: note\n---\nAn uploaded image`);
  await page.getByLabel('Upload image', { exact: true }).setInputFiles({ name: 'photo.png', mimeType: 'image/png', buffer: png });
  await expect(page.getByLabel('Frontmatter and Markdown')).toHaveValue(/!\[image\]\(assets\/[a-f0-9]{64}\.png\)/);
  const draft = await page.getByLabel('Frontmatter and Markdown').inputValue();
  const filename = /assets\/([a-f0-9]{64}\.png)/.exec(draft)![1];
  await page.getByRole('button', { name: 'Save note' }).click();
  await page.getByText(title, { exact: true }).click();
  const image = page.locator('.markdown-preview img');
  await expect(image).toHaveAttribute('src', /^blob:/);
  await expect.poll(() => image.evaluate((element) => (element as HTMLImageElement).naturalWidth)).toBe(1);
  const downloaded = await request.get(`/api/assets/${filename}`);
  expect(downloaded.ok()).toBeTruthy();
  expect(downloaded.headers()['content-type']).toBe('image/png');
  expect(downloaded.headers()['cache-control']).toBe('private, no-store');
  await page.reload();
  await expect(page.locator('.markdown-preview img')).toHaveAttribute('src', /^blob:/);
  expect(privateRequests).toContain('POST');
  expect(privateRequests).toContain('GET');
});

test('image upload errors leave the editor draft intact', async ({ page }) => {
  await connect(page, 'invalid-image-uploader');
  await page.getByRole('button', { name: 'New note' }).click();
  const draft = '---\ntitle: Retain draft\ntype: note\n---\nDo not discard';
  await page.getByLabel('Frontmatter and Markdown').fill(draft);
  await page.getByLabel('Upload image', { exact: true }).setInputFiles({ name: 'invalid.png', mimeType: 'image/png', buffer: Buffer.from('<svg></svg>') });
  await expect(page.getByRole('alert')).toContainText('unsupported image format');
  await expect(page.getByLabel('Frontmatter and Markdown')).toHaveValue(draft);
});

test('renders recipe-grid server SVGs and keeps readable offline source', async ({ page, context, request }) => {
  const title = `Recipe ${Date.now()}`;
  const recipe = `\`\`\`recipe-grid\ntitle: Lemon dressing\nyield: 2 servings\nprep:\n  - Set out a small bowl.\nnodes:\n  - id: oil\n    qty: 2\n    unit: tbsp\n    name: Olive oil\n  - id: lemon\n    qty: 1\n    unit: tbsp\n    name: Lemon juice\n  - id: whisk\n    op: Whisk together\n    inputs: [oil, lemon]\n  - id: finish\n    op: Taste and serve\n    inputs: [whisk]\n\`\`\``;
  const recipeRequests: string[] = [];
  page.on('request', (pending) => {
    if (new URL(pending.url()).pathname === '/api/recipe-grid/render') recipeRequests.push(pending.postData() || '');
  });
  await connect(page, 'recipe-grid-preview');
  await createNote(page, title, `Recipe intro.\n\n<pre><code class="language-recipe-grid">forged placeholder</code></pre>\n\n${recipe}\n\nRecipe outro.`);
  await page.getByText(title, { exact: true }).click();
  const preview = page.locator('.recipe-grid-preview');
  const image = preview.locator('img');
  await expect(image).toHaveAttribute('src', /^blob:/);
  await expect(image).toHaveAttribute('alt', 'Recipe table');
  await expect.poll(() => image.evaluate((element) => (element as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
  const noteId = new URL(page.url()).pathname.split('/').at(-1)!;
  const saved = await request.get(`/api/items/${noteId}`);
  expect(saved.ok()).toBeTruthy();
  const savedBody = (await saved.json()).body.join('\n');
  expect(savedBody).toContain(recipe);
  expect(savedBody).toContain('forged placeholder');
  expect(recipeRequests).toHaveLength(1);
  await preview.getByRole('button', { name: 'Show recipe source' }).click();
  await expect(preview.locator('pre')).toContainText('Lemon dressing');
  await preview.getByRole('button', { name: 'Show recipe table' }).click();
  await expect(preview.locator('img')).toBeVisible();

  await context.setOffline(true);
  await page.reload();
  await expect(page.locator('.recipe-grid-preview pre')).toContainText('Lemon dressing');
  await expect(page.locator('.recipe-grid-error')).toContainText('Recipe table unavailable');
  await wipe(context);
});

test('invalid recipe-grid content falls back to its fenced source', async ({ page }) => {
  const title = `Invalid recipe ${Date.now()}`;
  await connect(page, 'invalid-recipe-grid');
  await createNote(page, title, 'Before.\n\n```recipe-grid\ntitle: Missing nodes\nyield: 1 serving\nnodes: []\n```\n\nAfter.');
  await page.getByText(title, { exact: true }).click();
  const preview = page.locator('.recipe-grid-preview');
  await expect(preview.locator('pre')).toContainText('Missing nodes');
  await expect(preview.locator('.recipe-grid-error')).toContainText('nodes');
  await expect(preview.locator('img')).toHaveCount(0);
  await expect(page.locator('.markdown-preview')).toContainText('Before.');
  await expect(page.locator('.markdown-preview')).toContainText('After.');
});

test('restores the durable Automerge replica before reconnecting', async ({ page, context }) => {
  const title = `Durable ${Date.now()}`;
  await connect(page, 'durable-browser');
  await createNote(page, title, 'available after reload');
  await context.setOffline(true);
  await page.reload();
  await expect(page.getByText(title, { exact: true })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole('button', { name: 'New note' })).toBeVisible();
  await wipe(context);
});

test('synchronizes two browser replicas through same-origin api sync', async ({ browser }) => {
  const firstContext = await browser.newContext();
  const secondContext = await browser.newContext();
  const first = await firstContext.newPage();
  const second = await secondContext.newPage();
  const title = `Converged ${Date.now()}`;
  try {
    await connect(first, 'browser-one');
    await connect(second, 'browser-two');
    await createNote(first, title, 'through the central server');
    await expect(second.getByText(title, { exact: true })).toBeVisible({ timeout: 45_000 });
  } finally {
    await firstContext.close();
    await secondContext.close();
  }
});

test('converges with a native client through the shared api sync endpoint', async ({ page }) => {
  test.skip(process.env.XO_NATIVE_FIXTURE !== '1', 'requires the native fixture imported by CI');
  await connect(page, 'native-reader');
  await expect(page.getByText('Native browser fixture', { exact: true })).toBeVisible({ timeout: 45_000 });
  await page.getByText('Native browser fixture', { exact: true }).click();
  await expect(page.locator('.markdown-preview')).toContainText('synchronized from the native client');
});

test('receives authoritative HTTP API changes through api sync', async ({ page, request }) => {
  const title = `API ${Date.now()}`;
  await connect(page, 'api-browser');
  await createNote(page, title, 'created in browser');
  await page.getByText(title, { exact: true }).click();
  await expect(page).toHaveURL(/\/views\/notes\/[a-z2-7]{7}/);
  const noteId = new URL(page.url()).pathname.split('/').at(-1)!;
  const fetched = await request.get(`/api/items/${noteId}`);
  expect(fetched.ok()).toBeTruthy();
  expect((await fetched.json()).body).toContain('created in browser');

  const patched = await request.patch(`/api/items/${noteId}`, {
    headers: { 'content-type': 'application/json' },
    data: { body: 'updated by the HTTP API' },
  });
  expect(patched.ok()).toBeTruthy();
  await expect(page.locator('.markdown-preview')).toContainText('updated by the HTTP API', { timeout: 45_000 });
});

test('queues an offline mutation and synchronizes it after reconnect', async ({ browser }) => {
  const writerContext = await browser.newContext();
  const readerContext = await browser.newContext();
  const writer = await writerContext.newPage();
  const reader = await readerContext.newPage();
  const title = `Offline ${Date.now()}`;
  try {
    await connect(writer, 'offline-writer');
    await connect(reader, 'online-reader');
    await writerContext.setOffline(true);
    await createNote(writer, title, 'created without connectivity');
    await expect(reader.getByText(title, { exact: true })).not.toBeVisible();
    await writerContext.setOffline(false);
    await expect(reader.getByText(title, { exact: true })).toBeVisible({ timeout: 45_000 });
  } finally {
    await writerContext.setOffline(false);
    await writerContext.close();
    await readerContext.close();
  }
});

test('retains concurrent browser revisions after offline edits', async ({ browser }) => {
  const firstContext = await browser.newContext();
  const secondContext = await browser.newContext();
  const first = await firstContext.newPage();
  const second = await secondContext.newPage();
  const title = `Conflict ${Date.now()}`;
  try {
    await connect(first, 'conflict-one');
    await connect(second, 'conflict-two');
    await createNote(first, title, 'shared base');
    await expect(second.getByText(title, { exact: true })).toBeVisible({ timeout: 45_000 });
    await first.getByText(title, { exact: true }).click();
    await second.getByText(title, { exact: true }).click();
    await firstContext.setOffline(true);
    await secondContext.setOffline(true);
    for (const [page, body] of [[first, 'first offline branch'], [second, 'second offline branch']] as const) {
      await page.getByRole('button', { name: 'Edit' }).click();
      const editor = page.getByRole('textbox', { name: 'Frontmatter and Markdown' });
      const markdown = await editor.inputValue();
      await editor.fill(markdown.replace(/(---[\s\S]*?---)[\s\S]*/, `$1\n${body}`));
      await page.getByRole('button', { name: 'Save note' }).click();
    }
    await firstContext.setOffline(false);
    await secondContext.setOffline(false);
    await expect(first.getByText('conflict', { exact: true })).toBeVisible({ timeout: 45_000 });
    await expect(second.getByText('conflict', { exact: true })).toBeVisible({ timeout: 45_000 });
  } finally {
    await firstContext.setOffline(false);
    await secondContext.setOffline(false);
    await firstContext.close();
    await secondContext.close();
  }
});

test('wipes the browser replica and returns to client onboarding', async ({ page }) => {
  await connect(page, 'wipe-browser');
  await page.getByRole('button', { name: 'Open navigation' }).click();
  await page.getByRole('button', { name: 'Settings' }).click();
  page.once('dialog', (dialog) => dialog.accept());
  await page.getByRole('button', { name: 'Sign out and wipe this browser' }).click();
  await expect(page.getByLabel('Client ID')).toBeVisible();
});

test('prevents mobile focus zoom and horizontal overflow', async ({ page }) => {
  await page.goto('/');
  const viewport = await page.locator('meta[name="viewport"]').getAttribute('content');
  expect(viewport).toContain('width=device-width');
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});
