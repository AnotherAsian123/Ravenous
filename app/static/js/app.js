// Drop zone: accept dropped links/text and submit them.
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

// Toasts: short, friendly summaries. Full detail always lives in the log file.
function showToast(detail) {
  const container = document.getElementById("toasts");
  const el = document.createElement("div");
  el.className = `toast toast-${detail.level || "info"}`;
  el.textContent = detail.message;
  el.addEventListener("click", () => {
    el.classList.add("toast-out");
    setTimeout(() => el.remove(), 350);
  });
  container.appendChild(el);
  setTimeout(() => {
    if (el.isConnected) {
      el.classList.add("toast-out");
      setTimeout(() => el.remove(), 350);
    }
  }, 6000);
}

document.body.addEventListener("toast", (e) => showToast(e.detail));
