/* Связь — PWA service worker.
 *
 * Three jobs only:
 *  - keep the app shell available offline (network-first HTML, cache-first
 *    hashed assets, so a new deploy is picked up on the next launch);
 *  - show a blind Web Push notification (the relay never sends message text,
 *    the wording is composed here, locally);
 *  - focus/open the app on notification tap.
 */

const VERSION = "svyaz-node-1.2.3";
const SHELL_CACHE = `${VERSION}-shell`;
const ASSET_CACHE = `${VERSION}-assets`;
const SHELL_FILES = ["/", "/manifest.webmanifest", "/manifest.ru.webmanifest", "/icons/icon-192.png?v=1.2.3"];

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(SHELL_CACHE);
      await Promise.all(
        SHELL_FILES.map((file) => cache.add(new Request(file, { cache: "reload" }))).map((p) =>
          p.catch(() => undefined),
        ),
      );
      await self.skipWaiting();
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      const names = await caches.keys();
      await Promise.all(
        names.filter((name) => !name.startsWith(VERSION)).map((name) => caches.delete(name)),
      );
      await self.clients.claim();
    })(),
  );
});

self.addEventListener("message", (event) => {
  if (event.data?.type === 'language' && ['ru','en'].includes(event.data.locale)) {
    event.waitUntil(caches.open(SHELL_CACHE).then(cache => cache.put('/.ui-language', new Response(event.data.locale))));
  }
  if (event.data && event.data.type === "skip-waiting") void self.skipWaiting();
});

function isHashedAsset(url) {
  return url.pathname.startsWith("/assets/");
}

async function cacheFirst(request) {
  const cache = await caches.open(ASSET_CACHE);
  const hit = await cache.match(request);
  if (hit) return hit;
  const response = await fetch(request);
  if (response && response.ok) await cache.put(request, response.clone());
  return response;
}

/**
 * WebKit refuses to use a navigation response that has `redirected: true`
 * ("Response served by service worker has redirections"), so a followed
 * redirect is re-wrapped into a plain response before it is returned/cached.
 */
async function cleanResponse(response) {
  if (!response || !response.redirected) return response;
  const body = await response.blob();
  return new Response(body, {
    status: response.status,
    statusText: response.statusText,
    headers: response.headers,
  });
}

async function networkFirstShell(request) {
  const cache = await caches.open(SHELL_CACHE);
  try {
    const response = await cleanResponse(await fetch(request));
    if (response && response.ok) await cache.put("/", response.clone());
    return response;
  } catch (error) {
    const hit = (await cache.match("/")) || (await cache.match("/index.html"));
    if (hit) return hit;
    throw error;
  }
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  // Never intercept the relay API, websocket upgrade or server-rendered pages
  // (invite cards, the public /download page and its /apps short link; release
  // files live under /api/releases/ and are covered by the /api/ rule).
  if (
    url.pathname.startsWith("/bridge/") ||
    url.pathname.startsWith("/api/") ||
    url.pathname.startsWith("/ws") ||
    url.pathname.startsWith("/invite/") ||
    url.pathname.startsWith("/join/") ||
    url.pathname.startsWith("/releases/") ||
    url.pathname.startsWith("/licenses/") ||
    url.pathname === "/licenses" ||
    url.pathname === "/download" ||
    url.pathname === "/download/" ||
    url.pathname === "/apps" ||
    url.pathname === "/apps/" ||
    url.pathname === "/api"
  ) {
    return;
  }
  if (request.mode === "navigate") {
    event.respondWith(networkFirstShell(request));
    return;
  }
  if (isHashedAsset(url)) {
    event.respondWith(cacheFirst(request));
    return;
  }
  if (SHELL_FILES.includes(url.pathname) || url.pathname.startsWith("/icons/")) {
    event.respondWith(cacheFirst(request).catch(() => fetch(request)));
  }
});

async function pushText(kind, data) {
  const saved = await caches.match('/.ui-language').then(r => r?.text()).catch(() => undefined);
  const ru = /^ru/i.test(saved || self.navigator.language);
  if (kind === "call") {
    const title = data.has_video ? (ru ? 'Входящий видеозвонок' : 'Incoming video call') : (ru ? 'Входящий звонок' : 'Incoming call');
    const body = ru ? 'Откройте приложение, чтобы ответить.' : 'Open the app to answer.';
    return { title: `${ru ? 'Связь' : 'Svyaz'} — ${title}`, body: data.caller_name ? `${data.caller_name} · ${body}` : body };
  }
  if (!ru) return {title: 'Svyaz — New message', body: 'Open the app to read it.'};
  return { title: "Связь — Новое сообщение", body: "Откройте приложение, чтобы прочитать." };
}

const CALL_VIBRATION = [500, 250, 500, 250, 500, 250, 800];

async function closeCallNotifications(callId) {
  const shown = await self.registration.getNotifications();
  for (const n of shown) {
    const d = n.data || {};
    if (d.type === "call_incoming" && (!callId || d.call_id === callId)) n.close();
  }
}

self.addEventListener("push", (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch {
    data = {};
  }
  const chatId = typeof data.chat_id === "string" ? data.chat_id : "";
  const callId = typeof data.call_id === "string" ? data.call_id : "";
  const type = typeof data.type === "string" ? data.type : "";

  if (type === "call_ended") {
    event.waitUntil(closeCallNotifications(callId));
    return;
  }

  const isCall = type === "call_incoming" || data.kind === "call";
  const kind = isCall ? "call" : typeof data.kind === "string" ? data.kind : "message";
  const tag =
    typeof data.tag === "string" && data.tag ? data.tag : isCall && callId ? `call-${callId}` : chatId || kind;
  const options = {
    icon: "/icons/icon-192.png?v=1.2.3",
    badge: "/icons/icon-192.png?v=1.2.3",
    tag,
    renotify: true,
    requireInteraction: isCall,
    data: {
      chat_id: chatId,
      kind,
      type: isCall ? "call_incoming" : type,
      call_id: callId,
      has_video: data.has_video === true,
    },
  };
  if (isCall) options.vibrate = CALL_VIBRATION;
  event.waitUntil(
    (async () => {
      const {title, body} = await pushText(kind, data);
      await self.registration.showNotification(title, {...options, body});
      if (self.navigator && typeof self.navigator.setAppBadge === "function") {
        await self.navigator.setAppBadge(1).catch(() => undefined);
      }
    })(),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  event.waitUntil(
    (async () => {
      const target = new URL("/", self.location.origin);
      if (typeof data.chat_id === "string" && data.chat_id) {
        target.searchParams.set("chat", data.chat_id);
      }
      if (data.type === "call_incoming" && data.call_id) {
        target.searchParams.set("call", data.call_id);
        await closeCallNotifications(data.call_id);
      }
      const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      for (const client of windows) {
        if (!client.url.startsWith(self.location.origin)) continue;
        try {
          if (typeof client.navigate === "function") await client.navigate(target.href);
        } catch {
          /* focusing an older client is still better than nothing */
        }
        await client.focus().catch(() => undefined);
        if (self.navigator && typeof self.navigator.clearAppBadge === "function") {
          await self.navigator.clearAppBadge().catch(() => undefined);
        }
        return;
      }
      await self.clients.openWindow(target.href);
    })(),
  );
});
