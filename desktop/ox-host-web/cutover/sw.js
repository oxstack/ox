// Stage 2 retirement worker. It is served at /sw.js once the device gates close.
// It answers no requests and stores nothing: after this worker releases the
// registration, the migration page is fetched from the host like any other page.
self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const key of await caches.keys())
        if (key.startsWith("ox-remote-shell-")) await caches.delete(key);
      // Release the open tab even when the browser keeps the old client until
      // its next navigation. Claiming is best effort; unregistering is not.
      try {
        await self.clients.claim();
      } catch {}
      await self.registration.unregister();
    })(),
  );
});
