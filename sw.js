const CACHE_NAME = 'tembipu-pwa-v1';

const CORE_ASSETS = [
  './',
  './index.html',
  './manifest.webmanifest',
  './icon-192.png',
  './icon-512.png',
  './icon-maskable-512.png',
];

function extractTrunkAssets(html) {
  const matches = html.match(/\.\/(?:styles|tembipu)-[A-Za-z0-9_-]+(?:\.css|\.js|_bg\.wasm)/g);
  return matches ? [...new Set(matches)] : [];
}

async function precacheAppShell(cache) {
  await cache.addAll(CORE_ASSETS);
  try {
    const resp = await fetch('./index.html', { cache: 'no-cache' });
    if (resp && resp.ok) {
      await cache.put('./index.html', resp.clone());
      await cache.put('./', resp.clone());
      const html = await resp.text();
      const trunkAssets = extractTrunkAssets(html);
      if (trunkAssets.length > 0) {
        await cache.addAll(trunkAssets);
      }
    }
  } catch {
    // Offline during update check; keep existing cached shell
  }
}

self.addEventListener('install', (event) => {
  self.skipWaiting();
  event.waitUntil(caches.open(CACHE_NAME).then(precacheAppShell));
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)))
      )
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;

  const url = new URL(req.url);
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return;

  const isSameOrigin = url.origin === self.location.origin;

  // Navigation requests: network-first, updating cached hashed assets, fallback to cached index.html
  if (isSameOrigin && req.mode === 'navigate') {
    event.respondWith(
      fetch(req)
        .then(async (resp) => {
          if (resp && resp.ok) {
            const cache = await caches.open(CACHE_NAME);
            await cache.put('./index.html', resp.clone());
            await cache.put('./', resp.clone());
            const html = await resp.clone().text();
            const assets = extractTrunkAssets(html);
            if (assets.length > 0) {
              await Promise.all(
                assets.map((a) =>
                  cache.match(a).then((hit) => (hit ? null : cache.add(a).catch(() => null)))
                )
              );
            }
          }
          return resp;
        })
        .catch(async () => {
          const cache = await caches.open(CACHE_NAME);
          return (await cache.match('./index.html')) || (await cache.match('./'));
        })
    );
    return;
  }

  // Same-origin static assets (JS, WASM, CSS, manifest, icons): cache-first
  if (isSameOrigin) {
    event.respondWith(
      caches.match(req).then((cached) => {
        if (cached) return cached;
        return fetch(req).then((resp) => {
          if (resp && resp.ok) {
            const clone = resp.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(req, clone));
          }
          return resp;
        });
      })
    );
    return;
  }

  // Cross-origin Google Fonts: cache-first with clean offline fallback (ChromeOS has Roboto natively)
  if (url.hostname === 'fonts.googleapis.com' || url.hostname === 'fonts.gstatic.com') {
    event.respondWith(
      caches.match(req).then((cached) => {
        if (cached) return cached;
        return fetch(req)
          .then((resp) => {
            if (resp && (resp.ok || resp.type === 'opaque')) {
              const clone = resp.clone();
              caches.open(CACHE_NAME).then((cache) => cache.put(req, clone));
            }
            return resp;
          })
          .catch(() => new Response('', { status: 200, headers: { 'Content-Type': 'text/css' } }));
      })
    );
  }
});
