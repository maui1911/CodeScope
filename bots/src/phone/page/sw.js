// Keeps the page's own files on the phone, so it opens and says so when the host is out of reach.
// It keeps nothing of what the host answers: every other request goes past it. The host puts the
// RELEASE above this. Each release has a cache of its own, filled whole or not at all, so a page
// is never made of two.

const FILES = ['/', '/app.js', '/read.js', '/cockpit.js', '/style.css', '/logo.svg', '/icon-192.png', '/manifest.webmanifest'];

self.addEventListener('install', (event) => {
  event.waitUntil(caches.open(RELEASE).then((kept) => kept.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', (event) => {
  const old = (names) => Promise.all(names.filter((name) => name !== RELEASE).map((name) => caches.delete(name)));
  event.waitUntil(caches.keys().then(old).then(() => self.clients.claim()));
});

async function file(path) {
  const kept = await caches.open(RELEASE);
  return (await kept.match(path)) ?? fetch(path);
}

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  if (event.request.method === 'GET' && url.origin === self.location.origin && FILES.includes(url.pathname)) {
    event.respondWith(file(url.pathname));
  }
});
