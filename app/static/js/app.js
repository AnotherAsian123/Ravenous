// --- live updates: one SSE connection, forwarded as DOM events -------------
// htmx elements listen with hx-trigger="sse-queue from:body" etc.
const events = new EventSource("/api/events");

// Debounced queue refresh, held back while a sweep animation is running so
// the list never snaps mid-flight.
let queueTimer = null;
let sweeping = false;
function requestQueueRefresh() {
  clearTimeout(queueTimer);
  queueTimer = setTimeout(() => {
    if (sweeping) return; // sweep refreshes when it lands
    document.body.dispatchEvent(new Event("sse-queue"));
  }, 180);
}

events.addEventListener("queue", requestQueueRefresh);
events.addEventListener("digest", () => {
  document.body.dispatchEvent(new Event("sse-digest"));
});
events.addEventListener("job", (e) => {
  document.body.dispatchEvent(new Event("sse-job"));
  // history only changes when a job lands, so refresh it here instead of on
  // every queue tick
  document.body.dispatchEvent(new Event("sse-history"));
  let job = null;
  try {
    job = JSON.parse(e.data);
  } catch {
    /* malformed event: the bell still updates */
  }
  if (job) {
    showBubble(job);
    // finished download batch: sweep the completed cards into History
    if (job.kind === "download") sweepDoneCards();
  }
});

function reducedMotion() {
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

// --- batch completion: one choreographed sweep into the History tab ---------
// Mid-batch nothing moves (idiomorph keeps untouched cards perfectly still).
// When the batch job completes, every fully-downloaded card shrinks, arcs
// into the History tab as a stacked stream, the tab pulses, and the list
// closes ranks — the macOS drag-to-trash feel, aimed at History instead.
async function sweepDoneCards() {
  const refresh = () => document.body.dispatchEvent(new Event("sse-queue"));
  const tab = document.getElementById("tab-history");
  const body = document.getElementById("queue-body");
  // hidden tabs don't paint (and may not advance animations): skip the show
  if (!tab || !body || reducedMotion() || document.hidden) {
    refresh();
    return;
  }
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
  const cards = [...body.querySelectorAll(".post-card")].filter((c) => !freshIds.has(c.id));
  if (!cards.length) {
    refresh();
    return;
  }
  sweeping = true;
  clearTimeout(queueTimer);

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
    sweeping = false;
    refresh();
  };
  Promise.allSettled(flights).then(land);
  setTimeout(land, 1600 + cards.length * 70);
}

// --- single-card removal: collapse, then delete ------------------------------
function removeCard(btn, tweetId) {
  const card = btn.closest(".post-card");
  let deleted = false;
  const doDelete = () => {
    if (deleted) return;
    deleted = true;
    htmx.ajax("DELETE", `/api/queue/${tweetId}`, { target: "#queue-body", swap: "morph:innerHTML" });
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
function copyLinks(btn) {
  navigator.clipboard.writeText(btn.dataset.links || "").then(() => {
    showToast({ message: "Links copied to clipboard.", level: "success" });
  });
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
  title.textContent = `${job.status === "success" ? "✓" : job.status === "failed" ? "✗" : "⚠"} ${job.label}`;
  const body = document.createElement("span");
  body.textContent = job.detail + " — click to dismiss";
  el.append(title, document.createElement("br"), body);
}

document.body.addEventListener("toast", (e) => showToast(e.detail));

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
