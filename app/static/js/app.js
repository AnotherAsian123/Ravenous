// --- live updates: one SSE connection, forwarded as DOM events -------------
// htmx elements listen with hx-trigger="sse-queue from:body" etc.
const events = new EventSource("/api/events");
events.addEventListener("queue", () => {
  document.body.dispatchEvent(new Event("sse-queue"));
});
events.addEventListener("digest", () => {
  document.body.dispatchEvent(new Event("sse-digest"));
});
events.addEventListener("job", (e) => {
  document.body.dispatchEvent(new Event("sse-job"));
  try {
    showBubble(JSON.parse(e.data));
  } catch {
    /* malformed event: the bell still updates */
  }
});

// --- drop zone --------------------------------------------------------------
function handleDrop(event) {
  event.preventDefault();
  const zone = document.getElementById("dropzone");
  zone.classList.remove("dragover");
  const dt = event.dataTransfer;
  const text = dt.getData("text/uri-list") || dt.getData("text/plain") || "";
  if (!text.trim()) return;
  const area = document.getElementById("ingest-text");
  area.value = text;
  htmx.trigger(document.getElementById("ingest-form"), "submit");
}

// Paste: submit automatically when the paste contains a post link.
function maybeAutoSubmit(area) {
  if (/\/status(es)?\/\d+/.test(area.value)) {
    htmx.trigger(document.getElementById("ingest-form"), "submit");
  }
}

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
// Toasts: transient summaries (auto-fade). Bubbles: job outcomes that stay
// until clicked, then fade out.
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
