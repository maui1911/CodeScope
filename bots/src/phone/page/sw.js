// Keeps the page's own files on the phone, so it opens and says so when the host is out of reach.
// It keeps nothing of what the host answers: every other request goes past it.

const FILES = ['/', '/app.js', '/read.js', '/style.css', '/logo.svg', '/icon-192.png', '/manifest.webmanifest'];
const KEPT = 'page';

self.addEventListener('install', (event) => {
  event.waitUntil(caches.open(KEPT).then((kept) => kept.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', (event) => {
  event.waitUntil(self.clients.claim());
});

async function freshest(path) {
  const kept = await caches.open(KEPT);
  try {
    const answer = await fetch(path, { signal: AbortSignal.timeout(4000) });
    if (answer.ok) {
      await kept.put(path, answer.clone());
      return answer;
    }
    return (await kept.match(path)) ?? answer;
  } catch (error) {
    const old = await kept.match(path);
    if (old) return old;
    throw error;
  }
}

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  if (event.request.method === 'GET' && url.origin === self.location.origin && FILES.includes(url.pathname)) {
    event.respondWith(freshest(url.pathname));
  }
});
