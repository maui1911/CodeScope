// Keeps the page's own files on the phone, so it opens and says so when the host is out of reach.
// It keeps nothing of what the host answers: every other request goes past it. The host puts the
// RELEASE above this. Each release has a cache of its own, filled whole or not at all, so a page
// is never made of two.

const FILES = ['/', '/app.js', '/read.js', '/self.js', '/connect.js', '/cockpit.js', '/style.css', '/logo.svg', '/icon-192.png', '/manifest.webmanifest'];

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

// What the host sends is made in `push.rs`. A browser wants every push to show something, so one
// that takes another back shows too, without a sound.
self.addEventListener('push', (event) => {
  const { tag, title, body, silent } = event.data.json();
  event.waitUntil(self.registration.showNotification(title, { tag, body, silent, renotify: !silent, icon: '/icon-192.png' }));
});

// A tap only opens the page: an answer is given there, next to all there is to read.
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const { tag } = event.notification;
  const place = /^a_\d+$/.test(tag) ? `ask/${tag}` : 'host';
  event.waitUntil((async () => {
    const [page] = await self.clients.matchAll({ type: 'window' });
    if (!page) return self.clients.openWindow(`/#${place}`);
    page.postMessage({ go: place });
    return page.focus();
  })());
});

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);
  if (event.request.method === 'GET' && url.origin === self.location.origin && FILES.includes(url.pathname)) {
    event.respondWith(file(url.pathname));
  }
});
