// --- live updates: one SSE connection, forwarded as DOM events -------------
// htmx elements listen with hx-trigger="sse-queue from:body" etc.
function forward(name) {
  document.body.dispatchEvent(new Event(name));
}

// Debounced queue refresh, held back while a sweep animation is running so
// the list never snaps mid-flight.
let queueTimer = null;
let sweeping = false;
function requestQueueRefresh() {
  clearTimeout(queueTimer);
  queueTimer = setTimeout(() => {
    if (!sweeping) forward("sse-queue"); // a sweep refreshes when it lands
  }, 180);
}
// The same for a refresh that was already on its way when the sweep began.
document.addEventListener("htmx:beforeSwap", (e) => {
  if (sweeping && e.detail.target.id === "queue-body") e.detail.shouldSwap = false;
});

let greeted = false;
const onLiveEvent = {
  // Sent on every connection. After the first one, anything may have happened
  // while the connection was down (a sleeping phone, a container update).
  hello() {
    if (greeted) {
      ["sse-queue", "sse-history", "sse-digest", "sse-job"].forEach(forward);
      refreshJobs();
    }
    greeted = true;
  },
  queue: requestQueueRefresh,
  media(e) {
    updateChip(JSON.parse(e.data));
    refreshJobs();
  },
  started: refreshJobs,
  digest: () => forward("sse-digest"),
  history() {
    forward("sse-history");
    refreshJobs(); // a report shows which of its files are gone
  },
  job(e) {
    forward("sse-job");
    refreshJobs();
    // history changes when a job lands (or on the rare "history" event above),
    // so refresh it here instead of on every queue tick
    forward("sse-history");
    const job = JSON.parse(e.data);
    showBubble(job);
    // finished download batch: sweep the completed cards into History
    if (job.kind === "download") sweepDoneCards();
  },
};

function goLive() {
  const events = new EventSource("/api/events");
  for (const [name, handler] of Object.entries(onLiveEvent)) {
    events.addEventListener(name, handler);
  }
  events.onerror = () => {
    // The browser retries a dropped connection itself, but gives up on an
    // error page, such as a reverse proxy's while the container restarts.
    if (events.readyState === EventSource.CLOSED) setTimeout(goLive, 5000);
  };
}
goLive();

// One file changed status: tick its chip over without fetching the queue again.
function updateChip({ id, status }) {
  const chip = document.getElementById(`media-${id}`);
  if (!chip) return;
  chip.className = `media-chip media-${status}`;
  const label = chip.querySelector(".media-status");
  label.className = `media-status status-${status}`;
  label.textContent = status;
  chip.querySelector(".media-remove").disabled = !["pending", "failed"].includes(status);
}

// Something the server could not handle, or no answer at all.
for (const failure of ["htmx:responseError", "htmx:sendError"]) {
  document.addEventListener(failure, (e) => {
    if (e.detail.requestConfig?.verb === "get") return; // background refreshes
    showToast({
      message: e.detail.xhr.responseText || "Could not reach Ravenous. Is it still running?",
      level: "error",
    });
  });
}

function reducedMotion() {
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

// --- batch completion: one choreographed sweep into the History tab ---------
// Mid-batch nothing moves (idiomorph keeps untouched cards perfectly still).
// When the batch job completes, every fully-downloaded card shrinks, arcs
// into the History tab as a stacked stream, the tab pulses, and the list
// closes ranks — the macOS drag-to-trash feel, aimed at History instead.
async function sweepDoneCards() {
  const tab = document.getElementById("tab-history");
  // nobody is looking at the queue: skip the show
  if (reducedMotion() || document.hidden || !queueBody.offsetParent) {
    forward("sse-queue");
    return;
  }
  sweeping = true; // before the fetch: a refresh now would take the cards away
  clearTimeout(queueTimer);
  const refresh = () => {
    sweeping = false;
    forward("sse-queue");
  };
  // Diff against the fresh queue: cards that are about to disappear are the
  // completed ones (failed items always stay in the queue). This avoids any
  // dependency on event timing.
  let freshIds;
  try {
    const html = await (await fetch("/api/queue")).text();
    const doc = new DOMParser().parseFromString(html, "text/html");
    freshIds = new Set([...doc.querySelectorAll(".post-card")].map((c) => c.id));
  } catch {
    refresh();
    return;
  }
  const cards = [...queueBody.querySelectorAll(".post-card")].filter((c) => !freshIds.has(c.id));
  if (!cards.length) {
    refresh();
    return;
  }

  // the tab bar is sticky so this is always on screen; clamp anyway so the
  // flight can never aim outside the viewport
  const t = tab.getBoundingClientRect();
  const target = {
    x: Math.min(Math.max(t.left + t.width / 2, 16), window.innerWidth - 16),
    y: Math.min(Math.max(t.top + t.height / 2, 16), window.innerHeight - 16),
  };
  // huge batches: fly the first dozen cards, quietly collapse the rest —
  // 200 animating clones would jank weaker machines for no extra meaning
  const MAX_FLIGHTS = 12;
  const clones = [];
  const flights = cards.map((card, i) => {
    if (i >= MAX_FLIGHTS) {
      const r0 = card.getBoundingClientRect();
      card.style.overflow = "hidden";
      card.animate(
        [
          { height: `${r0.height}px`, marginBottom: "1rem", opacity: 1 },
          { height: "0px", marginBottom: "0rem", paddingTop: "0px", paddingBottom: "0px", opacity: 0 },
        ],
        { duration: 450, delay: 250, easing: "cubic-bezier(0.4, 0, 0.2, 1)", fill: "forwards" }
      );
      return Promise.resolve();
    }
    const r = card.getBoundingClientRect();
    const clone = card.cloneNode(true);
    // the flying card shows its final state, whatever the last refresh caught
    clone.querySelectorAll(".media-status").forEach((chip) => {
      chip.textContent = "done";
      chip.className = "media-status status-done";
    });
    Object.assign(clone.style, {
      position: "fixed",
      left: `${r.left}px`,
      top: `${r.top}px`,
      width: `${r.width}px`,
      margin: "0",
      zIndex: 120,
      pointerEvents: "none",
      willChange: "transform, opacity",
    });
    document.body.appendChild(clone);
    clones.push(clone);

    // the original quietly gives up its space while the clone flies
    card.style.visibility = "hidden";
    card.style.overflow = "hidden";
    card.animate(
      [
        { height: `${r.height}px`, marginBottom: "1rem", opacity: 1 },
        { height: "0px", marginBottom: "0rem", paddingTop: "0px", paddingBottom: "0px", opacity: 0 },
      ],
      { duration: 450, delay: 250, easing: "cubic-bezier(0.4, 0, 0.2, 1)", fill: "forwards" }
    );

    const dx = target.x - (r.left + r.width / 2);
    const dy = target.y - (r.top + r.height / 2);
    const flight = clone.animate(
      [
        { transform: "translate(0, 0) scale(1)", opacity: 1, offset: 0 },
        { transform: `translate(${dx * 0.45}px, ${dy * 0.45 - 36}px) scale(0.3)`, opacity: 0.9, offset: 0.6 },
        { transform: `translate(${dx}px, ${dy}px) scale(0.04)`, opacity: 0.15, offset: 1 },
      ],
      { duration: 620, delay: i * 70, easing: "cubic-bezier(0.5, 0, 0.3, 1)", fill: "forwards" }
    );
    return flight.finished.catch(() => {});
  });

  // Idempotent landing: normally fires when the flights finish, but a hard
  // timeout guarantees the queue can never wedge if animations stall
  // (backgrounded tab, throttled renderer).
  let landed = false;
  const land = () => {
    if (landed) return;
    landed = true;
    clones.forEach((c) => c.remove());
    tab.classList.remove("sweep-pulse");
    void tab.offsetWidth; // restart the pulse animation
    tab.classList.add("sweep-pulse");
    refresh();
  };
  Promise.allSettled(flights).then(land);
  setTimeout(land, 1600 + cards.length * 70);
}

// --- arrivals: a card rises into view once, when it is new ------------------
// Not a CSS animation: that would play again for every card whenever a tab is
// opened, because hidden elements restart theirs.
const queueBody = document.getElementById("queue-body");
const arrived = new WeakSet();
const arrivals = new MutationObserver((changes) => {
  if (reducedMotion()) return;
  for (const card of changes.flatMap((change) => [...change.addedNodes])) {
    // morphing moves cards by adding them again
    if (!card.matches?.(".post-card") || !card.isConnected || arrived.has(card)) continue;
    arrived.add(card);
    card.animate(
      [{ opacity: 0, transform: "translateY(8px)" }, { opacity: 1, transform: "none" }],
      { duration: 300, easing: "ease" }
    );
  }
});
for (const list of [queueBody, document.getElementById("history-body")]) {
  arrivals.observe(list, { childList: true });
}

// --- single-card removal: collapse, then delete ------------------------------
function removeCard(btn, tweetId) {
  const card = btn.closest(".post-card");
  let deleted = false;
  const doDelete = () => {
    if (deleted) return;
    deleted = true;
    changeQueue("DELETE", `/api/queue/${tweetId}`, false); // it has already moved
  };
  if (!card || reducedMotion() || document.hidden) {
    doDelete();
    return;
  }
  const r = card.getBoundingClientRect();
  card.style.overflow = "hidden";
  card
    .animate(
      [
        { height: `${r.height}px`, marginBottom: "1rem", opacity: 1, transform: "translateX(0)" },
        { height: `${r.height}px`, marginBottom: "1rem", opacity: 0, transform: "translateX(2.5rem)", offset: 0.55 },
        { height: "0px", marginBottom: "0rem", paddingTop: "0px", paddingBottom: "0px", opacity: 0, transform: "translateX(2.5rem)" },
      ],
      { duration: 420, easing: "cubic-bezier(0.4, 0, 0.2, 1)", fill: "forwards" }
    )
    .finished.then(doDelete)
    .catch(doDelete);
  setTimeout(doDelete, 600); // backstop if animations stall
}

// --- things that cannot be undone take two clicks -----------------------------
// The first click arms the button for a few seconds. True for the second one.
function confirmed(button, question) {
  if (button.classList.contains("armed")) {
    disarm(button);
    return true;
  }
  button.dataset.label = button.textContent;
  button.textContent = question;
  button.classList.add("armed");
  button.disarming = setTimeout(disarm, 4000, button);
  return false;
}

function disarm(button) {
  if (!button.classList.contains("armed")) return;
  clearTimeout(button.disarming);
  button.textContent = button.dataset.label;
  button.classList.remove("armed");
}

function clearQueue(button) {
  if (confirmed(button, "Remove everything?")) changeQueue("DELETE", "/api/queue");
}

// --- choosing images: remove one, or restore the removed ones ----------------
function removeMedia(tweetId, idx) {
  changeQueue("DELETE", `/api/queue/${tweetId}/media/${idx}`);
}

function restoreMedia(tweetId) {
  changeQueue("POST", `/api/queue/${tweetId}/restore`);
}

// The request leaves at once and the motion follows the server's answer, so
// "Download all" pressed right after an x never catches the removed image.
// Not htmx.ajax: from <body> it drops overlapping requests (quick clicks on
// several images), and from the clicked button it loses the morph extension
// once that button is gone, which rebuilds the whole list.
async function changeQueue(method, url, glide = true) {
  let resp, html;
  try {
    resp = await fetch(url, { method });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    html = await resp.text();
  } catch {
    showToast({ message: "Could not change the queue. Is Ravenous still running?", level: "error" });
    return;
  }
  const before = glide && !reducedMotion() && !document.hidden ? queuePlaces() : null;
  htmx.swap(queueBody, html, { swapStyle: "morph:innerHTML" }, { contextElement: queueBody });
  if (before) glideFrom(before);
  const trigger = resp.headers.get("HX-Trigger");
  if (trigger) showToast(JSON.parse(trigger).toast);
}

// What left fades where it stood, what stayed slides from its old place to its
// new one, what came back fades in.
const GLIDE = { duration: 220, easing: "cubic-bezier(0.4, 0, 0.2, 1)" };

// Cards by viewport position, chips by position inside their card (a card
// carries its chips along when it slides).
function queuePlaces() {
  const places = new Map();
  for (const card of queueBody.querySelectorAll(".post-card")) {
    const c = card.getBoundingClientRect();
    places.set(card, { x: c.left, y: c.top, rect: c });
    for (const chip of card.querySelectorAll(".media-chip")) {
      const r = chip.getBoundingClientRect();
      places.set(chip, { x: r.left - c.left, y: r.top - c.top, rect: r });
    }
  }
  return places;
}

function onScreen(rect) {
  return rect.bottom > 0 && rect.top < window.innerHeight;
}

function glideFrom(before) {
  // a glide still running from the previous click would skew the measurements
  for (const el of before.keys()) {
    el.getAnimations().forEach((a) => a.id === "glide" && a.cancel());
  }
  const after = queuePlaces();
  const glide = (el, from, to) => { el.animate([from, to], GLIDE).id = "glide"; };

  let carried = 0; // how far cards changing height already move the ones below
  for (const [el, now] of after) {
    const was = before.get(el);
    const isCard = el.matches(".post-card");
    if (!onScreen(now.rect) && !(was && onScreen(was.rect))) continue;
    if (!was) {
      // new cards animate in by themselves
      if (!isCard) glide(el, { opacity: 0, transform: "scale(0.9)" }, { opacity: 1, transform: "none" });
      continue;
    }
    const dx = was.x - now.x;
    const dy = was.y - now.y - (isCard ? carried : 0);
    if (Math.abs(dx) >= 1 || Math.abs(dy) >= 1) {
      glide(el, { transform: `translate(${dx}px, ${dy}px)` }, { transform: "none" });
    }
    const dh = was.rect.height - now.rect.height;
    if (isCard && Math.abs(dh) >= 1) {
      glide(el, { height: `${was.rect.height}px` }, { height: `${now.rect.height}px` });
      carried += dh;
    }
  }

  for (const [el, { rect }] of before) {
    // a removed chip that still has a parent sits in a removed card: it fades
    // along with that card
    if (after.has(el) || el.parentElement || !onScreen(rect)) continue;
    fadeOutAt(el, rect);
  }
}

function fadeOutAt(el, rect) {
  Object.assign(el.style, {
    position: "fixed",
    left: `${rect.left}px`,
    top: `${rect.top}px`,
    width: `${rect.width}px`,
    height: `${rect.height}px`,
    minWidth: "0",
    margin: "0",
    zIndex: 6, // under the sticky bars
    pointerEvents: "none",
  });
  document.body.appendChild(el);
  const remove = () => el.remove();
  el.animate(
    [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "scale(0.9)" }],
    { ...GLIDE, fill: "forwards" }
  ).finished.then(remove, remove);
}

// --- drop zone --------------------------------------------------------------
// Links gather in the box, by paste or drop, and nothing is looked up until
// "Add to queue". The lookup then runs in the background: the box is free
// again at once, so the next links can be pasted while it works.
const ingestForm = document.getElementById("ingest-form");
const ingestText = document.getElementById("ingest-text");
const LINK_RE = new RegExp(ingestForm.dataset.linkPattern, "gi");
const DRAFT_KEY = "ravenous-links";

// Post id -> link, each post once, in the order they were added.
function collectedLinks() {
  return new Map([...ingestText.value.matchAll(LINK_RE)].map((m) => [m[1], m[0]]));
}

function linksChanged() {
  const n = collectedLinks().size;
  document.getElementById("ingest-submit").textContent =
    n ? `Add ${n} link${n !== 1 ? "s" : ""} to queue` : "Add to queue";
  ingestText.rows = Math.min(10, Math.max(2, ingestText.value.split("\n").length));
  try {
    // a reload or a share from the phone must not lose what was gathered
    localStorage.setItem(DRAFT_KEY, ingestText.value);
  } catch {
    /* storage blocked: the box still works, it just is not remembered */
  }
}

function appendLinks(text) {
  const before = ingestText.value.trimEnd();
  ingestText.value = (before ? before + "\n" : "") + text.trim();
  ingestText.scrollTop = ingestText.scrollHeight;
  linksChanged();
}

function handleDrop(event) {
  event.preventDefault();
  const zone = document.getElementById("dropzone");
  zone.classList.remove("dragover");
  const dt = event.dataTransfer;
  const text = dt.getData("text/uri-list") || dt.getData("text/plain") || "";
  if (!text.trim()) return;
  if (text.search(LINK_RE) === -1) {
    showToast({ message: "No post links found in that drop.", level: "info" });
    return;
  }
  appendLinks(text);
}

// Start each pasted link on its own line; the browser does the paste itself.
ingestText.addEventListener("paste", (e) => {
  if (e.clipboardData.getData("text/plain").search(LINK_RE) === -1) return;
  const before = ingestText.value.slice(0, ingestText.selectionStart);
  // execCommand, unlike setting .value, keeps Ctrl+Z working
  if (before && !before.endsWith("\n")) document.execCommand("insertText", false, "\n");
});

ingestText.addEventListener("input", linksChanged);
ingestText.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) ingestForm.requestSubmit();
});

let lookingUp = 0;
function trackLookups(change) {
  lookingUp += change;
  const status = document.getElementById("ingest-status");
  status.textContent = lookingUp
    ? `Looking up ${lookingUp} link${lookingUp !== 1 ? "s" : ""}…`
    : "";
}

ingestForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  const links = collectedLinks();
  if (!links.size) {
    showToast({ message: "No post links found in that text.", level: "info" });
    return;
  }
  const threadMode = ingestForm.elements.thread_mode;
  const wasThread = threadMode.checked;
  const body = new URLSearchParams({ text: [...links.values()].join("\n") });
  if (wasThread) body.set("thread_mode", "true");
  ingestForm.reset();
  linksChanged();
  trackLookups(links.size);

  // Plain fetch rather than hx-post: htmx runs one request per form at a
  // time and drops all but the newest of those waiting.
  let retry;
  try {
    const resp = await fetch("/api/ingest", { method: "POST", body });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const outcome = JSON.parse(resp.headers.get("HX-Trigger"));
    retry = outcome.retry || [];
    showToast(outcome.toast);
  } catch {
    retry = [...links.keys()];
    showToast({
      message: "Lost touch with Ravenous while adding links. They are back in the box to try again.",
      level: "error",
      sticky: true,
    });
  }
  trackLookups(-links.size);
  if (retry.length) {
    if (!ingestText.value.trim()) threadMode.checked = wasThread;
    appendLinks(retry.map((id) => links.get(id)).join("\n"));
  }
  requestQueueRefresh();
});

try {
  ingestText.value = localStorage.getItem(DRAFT_KEY) || ingestText.value;
} catch {
  /* storage blocked */
}
linksChanged();

// Per-post "copy links" button.
async function copyLinks(btn) {
  const done = await copyText(btn.dataset.links);
  showToast(
    done
      ? { message: "Links copied to clipboard.", level: "success" }
      : { message: "The browser did not allow copying. Use “direct link” on each item instead.", level: "error" }
  );
}

async function copyText(text) {
  if (navigator.clipboard) {
    return navigator.clipboard.writeText(text).then(() => true, () => false);
  }
  // Browsers offer the clipboard only over https; at home this page usually
  // comes from a plain http://server:port address.
  const box = document.createElement("textarea");
  box.value = text;
  box.style.position = "fixed";
  box.style.opacity = "0";
  document.body.appendChild(box);
  box.select();
  const done = document.execCommand("copy");
  box.remove();
  return done;
}

// --- notification bell -------------------------------------------------------
function toggleBell() {
  const dropdown = document.getElementById("bell-dropdown");
  const open = dropdown.classList.toggle("open");
  if (open) {
    htmx.ajax("GET", "/api/notifications", "#bell-list").then(() => {
      // opening marks jobs seen server-side; clear the badge
      htmx.ajax("GET", "/api/notifications/badge", "#bell-badge-slot");
    });
  }
}

document.addEventListener("click", (e) => {
  const wrap = e.target.closest(".bell-wrap");
  if (!wrap) {
    document.getElementById("bell-dropdown")?.classList.remove("open");
  }
});

// --- jobs --------------------------------------------------------------------
// The Jobs tab shows the list, or the report of one job. It is only fetched
// while someone looks at it.
const jobsBody = document.getElementById("jobs-body");
const shownJob = { id: null, part: "downloads", all: false };
let jobsTimer = null;

function openJob(id, part = "downloads", all = false) {
  Object.assign(shownJob, { id, part, all });
  document.getElementById("bell-dropdown").classList.remove("open");
  document.getElementById("settings-panel").classList.remove("open");
  document.getElementById("tab-jobs").click();
  loadJobs();
}

function closeJob() {
  shownJob.id = null;
  loadJobs();
}

// Whenever the tab comes into view
let jobsWidth = 0;
new ResizeObserver(([{ contentRect }]) => {
  const appeared = !jobsWidth && contentRect.width;
  jobsWidth = contentRect.width;
  if (appeared) loadJobs();
}).observe(jobsBody);

// A running job reports every single file: at most one refresh in 1.5 seconds.
function refreshJobs() {
  jobsTimer ??= setTimeout(loadJobs, 1500);
}

async function loadJobs() {
  clearTimeout(jobsTimer);
  jobsTimer = null;
  if (!jobsWidth) return;
  const { id, part, all } = shownJob;
  let html;
  try {
    const resp = await fetch(id === null ? "/api/jobs" : `/api/jobs/${id}?part=${part}&all=${all}`);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    html = await resp.text();
  } catch {
    showToast({ message: "Could not load the jobs. Is Ravenous still running?", level: "error" });
    return;
  }
  if (id !== shownJob.id || part !== shownJob.part || all !== shownJob.all) return; // something else was opened
  document.getElementById("jobs-back").hidden = id === null;
  htmx.swap(jobsBody, html, { swapStyle: "morph:innerHTML" }, { contextElement: jobsBody });
}

// --- toasts and bubbles -------------------------------------------------------
// Toasts: transient summaries (auto-fade unless sticky). Bubbles: job outcomes
// that stay until clicked, then fade out.
function makeNotice(detail, className) {
  const container = document.getElementById("toasts");
  const el = document.createElement("div");
  el.className = className;
  el.addEventListener("click", () => {
    el.classList.add("toast-out");
    setTimeout(() => el.remove(), 350);
  });
  container.appendChild(el);
  return el;
}

function showToast(detail) {
  const el = makeNotice(detail, `toast toast-${detail.level || "info"}`);
  el.textContent = detail.message;
  if (detail.sticky) {
    el.textContent += " (click to dismiss)";
    return;
  }
  setTimeout(() => {
    if (el.isConnected) {
      el.classList.add("toast-out");
      setTimeout(() => el.remove(), 350);
    }
  }, 6000);
}

function showBubble(job) {
  const level = job.status === "success" ? "success" : job.status === "failed" ? "error" : "info";
  const el = makeNotice(job, `toast bubble toast-${level}`);
  const title = document.createElement("strong");
  const icon = { success: "✓", failed: "✗", stopped: "■" }[job.status] || "⚠";
  title.textContent = `${icon} ${job.label}`;
  const body = document.createElement("span");
  body.textContent = job.detail + " — click to dismiss";
  const report = document.createElement("button");
  report.className = "btn btn-ghost bubble-report";
  report.textContent = "Report";
  report.onclick = () => openJob(job.id); // and the click also dismisses
  el.append(title, document.createElement("br"), body, report);
}

document.body.addEventListener("toast", (e) => showToast(e.detail));

// --- history: list or carousel, as last chosen --------------------------------
const VIEW_KEY = "ravenous-history-view";

function savedView() {
  try {
    return localStorage.getItem(VIEW_KEY) === "carousel" ? "carousel" : "list";
  } catch {
    return "list"; // storage blocked
  }
}

function saveView(view) {
  try {
    localStorage.setItem(VIEW_KEY, view);
  } catch {
    /* storage blocked */
  }
}

// --- PWA -----------------------------------------------------------------
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/static/js/sw.js").catch(() => {});
}

// Share-target landing: /?shared=N
const sharedCount = new URLSearchParams(location.search).get("shared");
if (sharedCount !== null) {
  history.replaceState(null, "", "/");
  const n = parseInt(sharedCount, 10) || 0;
  showToast(
    n > 0
      ? { message: `Added ${n} shared post${n !== 1 ? "s" : ""} to the queue.`, level: "success" }
      : { message: "No new posts found in that share.", level: "info" }
  );
}
