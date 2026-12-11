/** Workbox serializes this function into the worker: use no module closures. */
export function visualPackCacheRoute({ sameOrigin, url }: { sameOrigin: boolean; url: URL }): boolean {
  if (!sameOrigin) return false;
  // Only a service worker has a registration; elsewhere nothing is routed here.
  const registration = (globalThis as unknown as { registration?: { scope: string } }).registration;
  if (!registration) return false;
  const scope = registration.scope;
  const prefix = new URL("__visual-packs/sha256/", scope).pathname;
  return url.pathname.startsWith(prefix)
    && /^[0-9a-f]{64}\.(jpg|png|webp|svg)$/.test(url.pathname.slice(prefix.length));
}
