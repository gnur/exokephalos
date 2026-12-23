import DOMPurify from 'dompurify';
import { marked } from 'marked';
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
    const document = new DOMParser().parseFromString(
      DOMPurify.sanitize(marked.parse(markdown, { async: false }) as string), 'text/html',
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
