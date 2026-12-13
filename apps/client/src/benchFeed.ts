// Temporary benchmark harness for the desktop performance layer.
//
// Renders a representative chat feed with the real application classes and CSS,
// then measures frame intervals while the message scroller scrolls and while the
// window is resized. `data-bench-mode="off"` re-enables the old
// `backdrop-filter` on the persistent chrome and on the pills that ride over the
// feed, so the same DOM/bundle can be compared A/B.
//
// This file is not part of the product build; it is deleted after measuring.

import "./styles.css";

const root = document.getElementById("root") as HTMLElement;

root.innerHTML = `
  <div class="app-shell">
    <aside class="sidebar">
      <div class="sidebar-head">
        <div class="profile">
          <div class="avatar"><span>С</span></div>
          <div class="profile-meta">
            <div class="profile-name">Связь</div>
            <div class="conn-state online">на связи</div>
          </div>
        </div>
        <div class="sidebar-search"><input placeholder="Поиск" /></div>
      </div>
      <div class="chat-list" id="chat-list"></div>
    </aside>
    <main class="main">
      <div class="chat-view">
        <header class="chat-head">
          <div class="avatar small-avatar"><span>А</span></div>
          <div class="chat-head-main">
            <div class="chat-head-title">Анна</div>
            <div class="chat-head-sub">в сети</div>
          </div>
          <div class="chat-head-actions">
            <button class="icon" type="button"></button>
            <button class="icon" type="button"></button>
            <button class="icon" type="button"></button>
          </div>
        </header>
        <div class="messages-wrap">
          <div class="messages" id="messages">
            <div class="messages-content" id="feed"></div>
          </div>
        </div>
        <div class="composer">
          <div class="composer-row">
            <button class="composer-plus" type="button"></button>
            <div class="composer-input-wrap">
              <textarea name="message" placeholder="Сообщение" rows="1"></textarea>
            </div>
            <button class="composer-send" type="button"></button>
          </div>
        </div>
      </div>
    </main>
  </div>
`;

const chatList = document.getElementById("chat-list") as HTMLElement;
for (let i = 0; i < 40; i += 1) {
  const row = document.createElement("div");
  row.className = `chat-item${i === 3 ? " active" : ""}${i % 7 === 0 ? " has-unread" : ""}`;
  row.innerHTML = `
    <div class="avatar"><span>${i}</span></div>
    <div class="chat-meta">
      <div class="chat-title-row"><span class="chat-title">Переписка ${i}</span>
        ${i % 5 === 0 ? '<span class="unread-badge">3</span>' : ""}</div>
      <div class="chat-preview"><span class="chat-preview-text">Последнее сообщение в этом чате</span></div>
    </div>
    <div class="chat-time">12:${String(10 + i).padStart(2, "0")}</div>
  `;
  chatList.appendChild(row);
}

const feed = document.getElementById("feed") as HTMLElement;
const PHOTO =
  "data:image/svg+xml;charset=utf-8," +
  encodeURIComponent(
    '<svg xmlns="http://www.w3.org/2000/svg" width="800" height="600"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#2b3a55"/><stop offset="1" stop-color="#6b4d3a"/></linearGradient></defs><rect width="800" height="600" fill="url(#g)"/><circle cx="300" cy="240" r="140" fill="#c9a06a" opacity="0.55"/></svg>',
  );

const TEXT = [
  "Привет! Посмотрел вчерашнюю запись, всё получилось",
  "Скинь, пожалуйста, документы до вечера — успеем обсудить",
  "Созвонимся в 19:30?",
  "Спасибо, всё работает. Проверил на телефоне и на ноутбуке, ссылки открываются.",
];

function dayDivider(label: string): HTMLElement {
  const el = document.createElement("div");
  el.className = "day-divider";
  el.innerHTML = `<span>${label}</span>`;
  return el;
}

function textRow(index: number, mine: boolean): HTMLElement {
  const el = document.createElement("div");
  el.className = `bubble-row ${mine ? "mine" : "theirs"}`;
  el.innerHTML = `
    <div class="bubble-stack">
      <div class="bubble ${mine ? "mine" : "theirs"}">
        <div class="text">${TEXT[index % TEXT.length]}</div>
        <div class="bubble-foot"><span>12:${String(index % 60).padStart(2, "0")}</span>
          <span class="status">${mine ? "✓✓" : ""}</span></div>
      </div>
    </div>`;
  return el;
}

function photoRow(index: number, mine: boolean): HTMLElement {
  const el = document.createElement("div");
  el.className = `bubble-row ${mine ? "mine" : "theirs"}`;
  el.innerHTML = `
    <div class="bubble-stack">
      <div class="bubble ${mine ? "mine" : "theirs"} bubble-visual">
        <button type="button" class="photo-button">
          <img class="media-photo" src="${PHOTO}" alt="фото" />
          <span class="photo-zoom"></span>
        </button>
        <div class="bubble-foot"><span>12:${String(index % 60).padStart(2, "0")}</span>
          <span class="status">${mine ? "✓✓" : ""}</span></div>
      </div>
    </div>`;
  return el;
}

function noteRow(index: number, mine: boolean): HTMLElement {
  const el = document.createElement("div");
  el.className = `bubble-row ${mine ? "mine" : "theirs"}`;
  el.innerHTML = `
    <div class="bubble-stack">
      <div class="bubble ${mine ? "mine" : "theirs"} bubble-note">
        <div class="video-note">
          <div class="video-note-play"><svg viewBox="0 0 24 24"><path d="M8 5v14l11-7z"/></svg></div>
          <span class="video-note-duration">0:01${index % 10}</span>
        </div>
        <div class="bubble-foot"><span>12:${String(index % 60).padStart(2, "0")}</span></div>
      </div>
    </div>`;
  return el;
}

const rows: HTMLElement[] = [];
for (let i = 0; i < 320; i += 1) {
  if (i % 28 === 0) rows.push(dayDivider(i === 0 ? "Сегодня" : "Вчера"));
  if (i % 4 === 0) rows.push(photoRow(i, i % 8 === 0));
  else if (i % 11 === 0) rows.push(noteRow(i, i % 22 === 0));
  else rows.push(textRow(i, i % 3 === 0));
}
const mountStart = performance.now();
feed.append(...rows);
const mountBuildMs = performance.now() - mountStart;

const messages = document.getElementById("messages") as HTMLElement;

function stats(deltas: number[]) {
  const sorted = [...deltas].sort((a, b) => a - b);
  const pick = (p: number) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))];
  const avg = deltas.reduce((sum, value) => sum + value, 0) / Math.max(1, deltas.length);
  return {
    frames: deltas.length,
    avg: Number(avg.toFixed(2)),
    p50: Number(pick(0.5).toFixed(2)),
    p95: Number(pick(0.95).toFixed(2)),
    max: Number(sorted[sorted.length - 1].toFixed(2)),
    slow32: deltas.filter((value) => value > 32).length,
  };
}

function runFrames(durationMs: number, onFrame: () => void): Promise<number[]> {
  return new Promise((resolve) => {
    const deltas: number[] = [];
    let last = 0;
    let start = 0;
    const step = (t: number) => {
      if (start === 0) {
        start = t;
        last = t;
      } else {
        deltas.push(t - last);
        last = t;
        onFrame();
        if (t - start >= durationMs) {
          resolve(deltas);
          return;
        }
      }
      requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  });
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

type Mode = "on" | "off";

function setMode(mode: Mode) {
  document.documentElement.dataset.benchMode = mode;
}

async function measureScroll(mode: Mode, durationMs = 3000) {
  setMode(mode);
  messages.scrollTop = 0;
  await sleep(120);
  let moved = 0;
  const deltas = await runFrames(durationMs, () => {
    const before = messages.scrollTop;
    messages.scrollTop = before + 24;
    moved += Math.abs(messages.scrollTop - before);
    if (messages.scrollTop + messages.clientHeight >= messages.scrollHeight - 1) {
      messages.scrollTop = 0;
    }
  });
  return { ...stats(deltas), moved, ...blurState() };
}

async function measureResize(mode: Mode, durationMs = 3000) {
  setMode(mode);
  await sleep(120);
  let frame = 0;
  const deltas = await runFrames(durationMs, () => {
    frame += 1;
    const height = 620 + Math.round(Math.sin(frame / 9) * 70);
    messages.style.height = `${height}px`;
  });
  messages.style.height = "";
  return { ...stats(deltas), ...blurState() };
}

function blurState() {
  return {
    head: getComputedStyle(document.querySelector(".chat-head") as Element).backdropFilter,
    pill: getComputedStyle(
      document.querySelector(".bubble.bubble-visual .bubble-foot") as Element,
    ).backdropFilter,
  };
}

declare global {
  interface Window {
    __bench: unknown;
  }
}

window.__bench = {
  ready: false,
  mountBuildMs,
  scroll: measureScroll,
  resize: measureResize,
  info() {
    return {
      rows: rows.length,
      mountBuildMs: Number(mountBuildMs.toFixed(1)),
      scrollHeight: messages.scrollHeight,
      clientHeight: messages.clientHeight,
      scrollWidth: document.documentElement.scrollWidth,
      innerWidth: window.innerWidth,
      headBlur: getComputedStyle(document.querySelector(".chat-head") as Element).backdropFilter,
      composerBlur: getComputedStyle(document.querySelector(".composer") as Element).backdropFilter,
      pillBlur: getComputedStyle(
        document.querySelector(".bubble.bubble-visual .bubble-foot") as Element,
      ).backdropFilter,
    };
  },
};

// `ready` flips after the first painted frame so the driver never measures the
// initial layout/style pass.
requestAnimationFrame(() => {
  requestAnimationFrame(() => {
    (window.__bench as { ready: boolean }).ready = true;
  });
});
