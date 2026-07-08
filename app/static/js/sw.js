// Minimal service worker: enables PWA install + share target.
// Network-first; this app is useless offline anyway (it talks to its server).
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));
self.addEventListener("fetch", (e) => {
  // passthrough — a fetch handler must exist for installability
});
