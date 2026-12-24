import DOMPurify from 'dompurify';
import { Marked } from 'marked';
import { useEffect, useRef } from 'react';

const MAX_UPLOAD_BYTES = 10 * 1024 * 1024;

export async function uploadImage(file: File, accessToken: string): Promise<string> {
  if (!file.size || file.size > MAX_UPLOAD_BYTES) throw new Error('Choose an image smaller than 10 MiB.');
  const headers: Record<string, string> = { 'content-type': file.type || 'application/octet-stream' };
  if (accessToken) headers.authorization = `Bearer ${accessToken}`;
  const response = await fetch('/api/assets', { method: 'POST', headers, body: file, credentials: 'omit', cache: 'no-store', redirect: 'error' });
  const result = await response.json() as { markdown?: string; error?: string };
  if (!response.ok || !result.markdown) throw new Error(result.error || `Image upload failed (${response.status}).`);
  return result.markdown;
}

/** Resolve only generated same-origin asset paths; never forward credentials to Markdown URLs. */
export function privateAssetUrl(source: string): string | undefined {
  const match = /^(?:\/?assets\/|\/api\/assets\/)([a-f0-9]{64}\.png)$/.exec(source);
  return match ? `/api/assets/${match[1]}` : undefined;
}

export function MarkdownPreview({ markdown, accessToken }: { markdown: string; accessToken: string }) {
  const container = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = container.current;
    if (!node) return;
    let active = true;
    const controller = new AbortController();
    const objectUrls: string[] = [];
    const recipeSources: string[] = [];
    const marker = `recipe-grid-${crypto.randomUUID()}`;
    const parser = new Marked();
    parser.use({
      renderer: {
        code(token) {
          if (token.lang?.trim() !== 'recipe-grid') return false;
          const index = recipeSources.push(token.text) - 1;
          return `<span class="${marker}-${index}">Recipe table</span>`;
        },
      },
    });
    const document = new DOMParser().parseFromString(
      DOMPurify.sanitize(parser.parse(markdown, { async: false }) as string), 'text/html',
    );
    const pending: { image: HTMLImageElement; url: string }[] = [];
    for (const image of document.querySelectorAll('img')) {
      const source = image.getAttribute('src') || '';
      const url = privateAssetUrl(source);
      if (url) {
        // Avoid an unauthenticated initial request when inserting the HTML.
        image.removeAttribute('src');
        image.removeAttribute('srcset');
        pending.push({ image, url });
      }
    }
    node.replaceChildren(...Array.from(document.body.childNodes));
    recipeSources.forEach((source, index) => {
      const mount = node.querySelector(`.${marker}-${index}`);
      if (!mount) return;
      const wrapper = document.createElement('section');
      wrapper.className = 'recipe-grid-preview';
      const sourceBlock = document.createElement('pre');
      const codeBlock = document.createElement('code');
      codeBlock.className = 'language-recipe-grid';
      codeBlock.textContent = source;
      sourceBlock.append(codeBlock);
      wrapper.append(sourceBlock);
      mount.replaceWith(wrapper);

      const headers: Record<string, string> = { 'content-type': 'application/json' };
      if (accessToken) headers.authorization = `Bearer ${accessToken}`;
      void fetch('/api/recipe-grid/render', {
        method: 'POST',
        headers,
        body: JSON.stringify({ source }),
        credentials: 'omit',
        cache: 'no-store',
        redirect: 'error',
        signal: controller.signal,
      }).then(async (response) => {
        if (!response.ok) {
          let details = '';
          if (response.headers.get('content-type')?.includes('application/json')) {
            try {
              details = (await response.json() as { error?: string }).error || '';
            } catch {
              details = '';
            }
          }
          throw new Error(response.status === 401 || response.status === 403
            ? 'Sign in with an account that can read this workspace to load the recipe table.'
            : details || 'Recipe table unavailable. Reconnect to retry.');
        }
        if (!response.headers.get('content-type')?.startsWith('image/svg+xml')) throw new Error('Recipe table response was not an SVG.');
        const objectUrl = URL.createObjectURL(await response.blob());
        if (!active) {
          URL.revokeObjectURL(objectUrl);
          return;
        }
        objectUrls.push(objectUrl);
        const image = document.createElement('img');
        image.className = 'recipe-grid-image';
        image.alt = 'Recipe table';
        image.src = objectUrl;
        const toggle = document.createElement('button');
        toggle.type = 'button';
        toggle.className = 'recipe-grid-source-toggle';
        toggle.textContent = 'Show recipe source';
        let showingSource = false;
        toggle.addEventListener('click', () => {
          showingSource = !showingSource;
          toggle.textContent = showingSource ? 'Show recipe table' : 'Show recipe source';
          wrapper.replaceChildren(...(showingSource ? [sourceBlock, toggle] : [image, toggle]));
        });
        wrapper.replaceChildren(image, toggle);
      }).catch((error: unknown) => {
        if (!active || (error instanceof DOMException && error.name === 'AbortError')) return;
        const message = document.createElement('p');
        message.className = 'recipe-grid-error';
        message.setAttribute('role', 'status');
        message.textContent = error instanceof TypeError || !(error instanceof Error)
          ? 'Recipe table unavailable. Reconnect to retry.'
          : error.message;
        wrapper.append(message);
      });
    });
    for (const { image, url } of pending) {
      const headers: Record<string, string> = {};
      if (accessToken) headers.authorization = `Bearer ${accessToken}`;
      void fetch(url, { headers, credentials: 'omit', cache: 'no-store', redirect: 'error', signal: controller.signal })
        .then(async (response) => {
          if (!response.ok || response.headers.get('content-type') !== 'image/png') throw new Error('Image unavailable');
          const blob = await response.blob();
          if (!active) return;
          const objectUrl = URL.createObjectURL(blob);
          objectUrls.push(objectUrl);
          image.src = objectUrl;
        })
        .catch(() => {
          if (active) image.title = 'Image unavailable. Reconnect or sign in again to load it.';
        });
    }
    return () => {
      active = false;
      controller.abort();
      for (const url of objectUrls) URL.revokeObjectURL(url);
      node.replaceChildren();
    };
  }, [markdown, accessToken]);
  return <div ref={container} className="markdown-body markdown-preview" />;
}
