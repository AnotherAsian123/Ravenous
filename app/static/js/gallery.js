// Looking at what was downloaded: a carousel through History and a full-size
// viewer. Both show the files on the server, so they work just as well once a
// post is gone from X.
//
// A file here is { file: "<post id>/<n>", kind, handle, text, link, ... }.

const byId = (id) => document.getElementById(id);
const original = (item) => `/files/${item.file}`;
const small = (item) => `/files/${item.file}/small`;
const clamp = (value, low, high) => Math.max(low, Math.min(high, value));

function makeVideo(item) {
  const video = document.createElement("video");
  video.src = original(item);
  video.poster = small(item);
  video.playsInline = true;
  if (item.kind === "gif" && !reducedMotion()) {
    // as on X: silent, and round and round
    video.muted = video.loop = video.autoplay = true;
  } else {
    video.controls = true;
    video.preload = "metadata";
  }
  return video;
}

// Dragging along a video's own controls must not turn the page.
function onControls(event) {
  const video = event.target.closest?.("video[controls]");
  return Boolean(video) && event.clientY > video.getBoundingClientRect().bottom - 80;
}

// --- viewer -------------------------------------------------------------------
const viewer = byId("viewer");
const viewerStage = byId("viewer-stage");
// `follow` is told which file is looked at, so the carousel can keep up
const viewing = { files: [], index: 0, total: 0, follow: null };

function openViewer(files, index, total = files.length, follow = null) {
  Object.assign(viewing, { files, total, follow });
  document.querySelectorAll("video[controls]").forEach((video) => video.pause());
  viewer.showModal();
  viewer.append(byId("toasts")); // nothing else can be above an open dialog
  showInViewer(index);
}

function showInViewer(index) {
  const { files, total, follow } = viewing;
  const item = files[index];
  if (!item) return;
  viewing.index = index;
  disarm(byId("viewer-delete"));
  let media;
  if (item.kind === "photo") {
    media = new Image();
    media.src = original(item);
    media.alt = item.text;
  } else {
    media = makeVideo(item);
  }
  media.onerror = () => {
    const note = document.createElement("p");
    note.textContent =
      "This file could not be shown. It may have been moved or deleted — see the log file for full details.";
    media.replaceWith(note);
  };
  viewerStage.replaceChildren(media);
  byId("viewer-title").textContent = `@${item.handle} · ${index + 1} / ${total}`;
  showCaption(item.text);
  byId("viewer-post").href = item.link;
  byId("viewer-save").href = original(item);
  byId("viewer-back").hidden = index === 0;
  byId("viewer-on").hidden = index === files.length - 1;
  follow?.(index);
}

// A line or two of the caption. "More" opens all of it over the photo, which
// therefore stays the same size under any caption.
const caption = byId("viewer-caption");
const captionText = byId("viewer-text");
const captionTags = byId("viewer-tags");
const captionMore = byId("viewer-more");

function showCaption(text) {
  // the hashtags that end a post are kept apart, unless they are all there is
  const words = text.replace(/(^|\s)\s*(?:[#＃][^\s#＃]+\s*)+$/, "");
  const tags = words.trim() ? text.slice(words.length).match(/[#＃][^\s#＃]+/g) ?? [] : [];
  captionText.textContent = (words.trim() || text.trim()).replace(/\n\s*\n/g, "\n");
  captionTags.replaceChildren(...tags.flatMap((tag) => {
    const el = document.createElement("span");
    el.textContent = tag;
    return [el, " "];
  }));
  openCaption(false);
}

function openCaption(open) {
  caption.classList.toggle("open", open);
  captionMore.textContent = open ? "Less" : "More";
  captionMore.ariaExpanded = open;
  const cut = captionText.scrollHeight > captionText.clientHeight;
  // invisible, not gone: the words must not change width
  captionMore.style.visibility = open || cut || captionTags.childNodes.length ? "" : "hidden";
}

captionMore.addEventListener("click", () => openCaption(!caption.classList.contains("open")));
addEventListener("resize", () => viewer.open && openCaption(caption.classList.contains("open")));

const turnViewer = (by) => showInViewer(viewing.index + by);
byId("viewer-back").addEventListener("click", () => turnViewer(-1));
byId("viewer-on").addEventListener("click", () => turnViewer(1));
byId("viewer-close").addEventListener("click", () => viewer.close());
viewerStage.addEventListener("click", (e) => e.target === viewerStage && viewer.close());
viewer.addEventListener("close", () => {
  viewerStage.replaceChildren(); // stops a video
  viewer.after(byId("toasts"));
});
// not on the viewer: a button that was just used and then hides loses the focus
document.addEventListener("keydown", (e) => {
  if (!viewer.open) return;
  if (e.key === "ArrowLeft") turnViewer(-1);
  else if (e.key === "ArrowRight") turnViewer(1);
  else return;
  e.preventDefault();
});

byId("viewer-delete").addEventListener("click", async (e) => {
  const button = e.currentTarget;
  if (!confirmed(button, "Confirm?")) return;
  const { files, index } = viewing;
  const item = files[index];
  button.disabled = true;
  let resp = null;
  try {
    resp = await fetch(`/api/files/${item.file}`, { method: "DELETE" });
  } catch {
    /* no answer at all */
  }
  button.disabled = false;
  if (!resp?.ok) {
    const told = resp?.headers.get("HX-Trigger");
    showToast(told
      ? JSON.parse(told).toast
      : { message: "Could not delete the file. Is Ravenous still running?", level: "error" });
    return;
  }
  showToast({ message: "Deleted from the server.", level: "success" });
  files.splice(files.indexOf(item), 1);
  viewing.total -= 1;
  if (!files.length) viewer.close();
  // someone may have turned the page meanwhile
  else showInViewer(Math.min(viewing.index > index ? viewing.index - 1 : viewing.index, files.length - 1));
});

let touch = null;
viewer.addEventListener("touchstart", (e) => {
  // two fingers zoom, and one moves around in a zoomed picture
  const swipe = e.touches.length === 1 && visualViewport.scale < 1.05;
  touch = swipe && !onControls({ target: e.target, clientY: e.touches[0].clientY }) ? e.touches[0] : null;
}, { passive: true });
viewer.addEventListener("touchend", (e) => {
  if (!touch) return;
  const dx = e.changedTouches[0].clientX - touch.clientX;
  const dy = e.changedTouches[0].clientY - touch.clientY;
  if (Math.abs(dx) > 60 && Math.abs(dx) > 1.5 * Math.abs(dy)) turnViewer(dx < 0 ? 1 : -1);
  touch = null;
});

// Files listed on the page open among their neighbours. Their details are in
// data attributes, on the file itself or on the card around it.
document.addEventListener("click", (e) => {
  const clicked = e.target.closest("[data-file]");
  if (!clicked) return;
  const all = [...clicked.closest("[data-gallery]").querySelectorAll("[data-file]")];
  const files = all.map((el) => ({ ...el.closest("[data-handle]").dataset, ...el.dataset }));
  openViewer(files, all.indexOf(clicked));
});

// --- carousel -----------------------------------------------------------------
// GramGlean's carousel. One number, `pos`, says what is in the middle (4.37 is
// a good third of the way from the fifth file to the sixth). Size, place, tilt
// and fade of every slide follow from its distance to `pos`, so nothing ever
// snaps. A drag moves `pos` along with the finger; on release, or for an arrow
// or a key, a spring carries it to a whole number, starting at the speed it has.
//
// It runs only while something moves, and touches at most 7 slides. Only the
// middle one loads its original, and only once it has come to rest.
const SIDES = 2; // neighbours shown on each side
const REACH = SIDES + 1; // and one more waiting, invisible
// by distance from the middle:
const SCALE = [1, 0.52, 0.34, 0.26];
const SCALE_NARROW = [1, 0.6, 0.4, 0.3]; // phones: the sides go behind the middle
const OPACITY = [1, 0.82, 0.5, 0];
const TILT = [0, 14, 22, 26]; // degrees
const DEPTH = [0, -60, -120, -170]; // pixels
const GAP = 18;
const WIDEST = 0.58; // of the stage: beyond that the neighbours run off its sides
const OVERLAP_NARROW = 0.45;
// About 0.6 seconds with a hint of a bounce
const STIFFNESS = (2 * Math.PI / 0.6) ** 2;
const DAMPING = (4 * Math.PI * (1 - 0.18)) / 0.6;
const FLICK = 0.16; // seconds of the release speed that count towards where it stops
const MAX_FLING = 3; // files one flick can travel

const historyBody = byId("history-body");
const filter = byId("history-filter");
const stage = byId("carousel-stage");
const slidesBox = byId("carousel-slides");

let page = { files: [], total: 0, posts: 0, more: false };
let stale = false; // History changed while the carousel was out of sight
let asked = 0;
let width = 0;
let height = 0;

let pos = 0;
let speed = 0;
let target = 0;
let centre = 0;
let frame = 0;
let lastTime = 0;
const slides = new Map(); // by file: { el, item, full }

const last = () => page.files.length - 1;
const narrow = () => width < 700;
const scales = () => (narrow() ? SCALE_NARROW : SCALE);

function between(table, distance) {
  const d = Math.min(Math.abs(distance), table.length - 1);
  const i = Math.min(Math.floor(d), table.length - 2);
  return table[i] + (table[i + 1] - table[i]) * (d - i);
}

function boxOf(item) {
  const aspect = item.width && item.height ? item.width / item.height : 0.8;
  const w = Math.min(height * 0.9 * aspect, width * WIDEST);
  return { w, h: w / aspect };
}

function makeSlide(item) {
  const el = document.createElement("div");
  el.className = "slide";
  const thumb = new Image();
  thumb.src = small(item);
  thumb.alt = `${item.kind} by @${item.handle}`;
  thumb.draggable = false;
  thumb.onload = () => {
    if (item.width && item.height) return;
    // some posts come without sizes
    item.width = thumb.naturalWidth;
    item.height = thumb.naturalHeight;
    paint();
  };
  el.append(thumb);
  if (item.kind !== "photo") {
    thumb.onerror = () => thumb.remove();
    const play = document.createElement("span");
    play.className = "media-play tile-play";
    play.textContent = "▶";
    el.append(play);
  }
  slidesBox.append(el);
  return { el, item, full: null };
}

// Puts every slide where it belongs for the current `pos`.
function paint() {
  if (!width || !page.files.length) return;
  const first = Math.max(0, centre - REACH);
  const near = page.files.slice(first, centre + REACH + 1);
  for (const [file, slide] of slides) {
    if (near.some((item) => item.file === file)) continue;
    slide.el.remove();
    slides.delete(file);
  }

  // Side by side at their present sizes, then moved so `pos` is in the middle
  const boxes = near.map(boxOf);
  const shown = boxes.map((box, k) => box.w * between(scales(), first + k - pos));
  const middles = [0];
  for (let k = 1; k < near.length; k++) {
    const half = (shown[k - 1] + shown[k]) / 2;
    middles.push(middles[k - 1] + (narrow() ? half * OVERLAP_NARROW : half + GAP));
  }
  let focus = (pos - first) * boxes[0].w;
  if (near.length > 1) {
    const k = clamp(Math.floor(pos) - first, 0, near.length - 2);
    focus = middles[k] + (middles[k + 1] - middles[k]) * (pos - first - k);
  }

  near.forEach((item, k) => {
    if (!slides.has(item.file)) slides.set(item.file, makeSlide(item));
    const { style } = slides.get(item.file).el;
    const { w, h } = boxes[k];
    const away = first + k - pos;
    style.width = `${w}px`;
    style.height = `${h}px`;
    style.transform =
      `translate3d(${middles[k] - focus - w / 2}px, ${-h / 2}px, ${between(DEPTH, away)}px) ` +
      `rotateY(${-Math.sign(away) * between(TILT, away)}deg) scale(${between(scales(), away)})`;
    style.opacity = between(OPACITY, away);
    style.zIndex = 100 - Math.round(Math.abs(away) * 10);
    style.pointerEvents = Math.abs(away) <= SIDES + 0.5 ? "auto" : "none";
  });

  const now = clamp(Math.round(pos), 0, last());
  if (now !== centre) {
    centre = now;
    describe();
    paint(); // with the neighbours of the new middle
    loadMore();
  }
}

function describe() {
  const item = page.files[centre];
  const empty = byId("carousel-empty");
  empty.hidden = Boolean(item);
  stage.hidden = byId("carousel-caption").hidden = !item;
  if (!item) {
    const { q, account, kind } = Object.fromEntries(new FormData(filter));
    if (q.trim()) empty.textContent = `No matches for “${q.trim()}”.`;
    else empty.textContent = account || kind ? "Nothing matches." : "Nothing downloaded yet.";
    return;
  }
  byId("carousel-title").textContent =
    `@${item.handle} · downloaded ${item.when} · ${centre + 1} / ${page.total}`;
  byId("carousel-text").textContent = item.text;
  byId("carousel-back").hidden = centre === 0;
  byId("carousel-on").hidden = centre === last();
}

function soften(slide) {
  slide.full?.remove(); // which also stops a video
  slide.full = null;
}

// The middle slide gets its original: decoded first, so the change from the
// small copy never holds up a frame. The others go back to their small copy.
function rest() {
  const item = page.files[centre];
  for (const slide of slides.values()) {
    if (slide.item.file !== item.file) soften(slide);
  }
  const slide = slides.get(item.file);
  if (!slide || slide.full) return;
  if (item.kind !== "photo") {
    slide.full = makeVideo(item);
    slide.el.append(slide.full);
    return;
  }
  const full = new Image();
  slide.full = full;
  full.className = "slide-full";
  full.alt = "";
  full.draggable = false;
  full.src = original(item);
  full.decode().then(
    () => slide.full === full && slide.el.append(full),
    () => {} // the small copy stays
  );
}

// --- motion
function tick(now) {
  let left = Math.min((now - lastTime) / 1000, 1 / 20); // no leap after a pause
  lastTime = now;
  while (left > 0) {
    const step = Math.min(left, 1 / 240); // small steps stay stable at any frame rate
    speed += (-STIFFNESS * (pos - target) - DAMPING * speed) * step;
    pos += speed * step;
    left -= step;
  }
  if (Math.abs(pos - target) < 0.0005 && Math.abs(speed) < 0.005) {
    jumpTo(target);
    return;
  }
  paint();
  frame = requestAnimationFrame(tick);
}

function stop() {
  cancelAnimationFrame(frame);
  frame = 0;
}

function jumpTo(index) {
  stop();
  target = clamp(index, 0, Math.max(0, last()));
  pos = target;
  speed = 0;
  paint();
  if (width && page.files.length) rest();
}

function goTo(index) {
  target = clamp(Math.round(index), 0, last());
  if (reducedMotion() || Math.abs(target - pos) > 2 * REACH) {
    jumpTo(target);
  } else if (!frame) {
    lastTime = performance.now();
    frame = requestAnimationFrame(tick);
  }
}

// --- drags and swipes
// Pixels that move the carousel by one file.
function stepSize() {
  const half = (boxOf(page.files[centre]).w * (1 + scales()[1])) / 2;
  return Math.max(80, narrow() ? half * OVERLAP_NARROW : half + GAP);
}

// Past either end it gives, but less and less.
function held(raw) {
  const give = (over) => (1 - 1 / (over * 0.55 + 1)) / 0.55;
  if (raw < 0) return -give(-raw);
  return raw > last() ? last() + give(raw - last()) : raw;
}

function follow(gesture, raw, time) {
  pos = held(raw);
  speed = 0;
  gesture.trail.push({ time, pos });
  if (gesture.trail.length > 24) gesture.trail.shift();
  paint();
}

function letGo({ trail, start }, time, flick) {
  const recent = trail.filter((point) => time - point.time <= 100);
  const [a, b] = [recent[0], recent.at(-1)];
  // held still before letting go: no speed
  speed = a && b.time > a.time && time - b.time <= 60 ? ((b.pos - a.pos) / (b.time - a.time)) * 1000 : 0;
  goTo(clamp(Math.round(pos + speed * flick), Math.round(start) - MAX_FLING, Math.round(start) + MAX_FLING));
}

let drag = null;
let dragged = false; // the click that ends a drag is not a click

stage.addEventListener("pointerdown", (e) => {
  dragged = false;
  if (e.button !== 0 || !page.files.length || onControls(e) || e.target.closest(".arrow")) return;
  stop(); // caught in mid-flight
  drag = { id: e.pointerId, x: e.clientX, y: e.clientY, start: pos, step: stepSize(), moving: false, trail: [] };
});

stage.addEventListener("pointermove", (e) => {
  if (drag?.id !== e.pointerId) return;
  const dx = e.clientX - drag.x;
  if (!drag.moving) {
    // up and down belongs to the page
    if (Math.abs(dx) < 8 || Math.abs(dx) < Math.abs(e.clientY - drag.y)) return;
    drag.moving = dragged = true;
    stage.setPointerCapture(e.pointerId);
  }
  follow(drag, drag.start - dx / drag.step, e.timeStamp);
});

function endDrag(e) {
  if (drag?.id !== e.pointerId) return;
  const ended = drag;
  drag = null;
  if (ended.moving) letGo(ended, e.timeStamp, FLICK);
  else goTo(target); // a tap in mid-flight does not freeze it
}
stage.addEventListener("pointerup", endDrag);
stage.addEventListener("pointercancel", endDrag);

// Trackpads: two fingers sideways
let wheel = null;
stage.addEventListener("wheel", (e) => {
  if (Math.abs(e.deltaX) <= Math.abs(e.deltaY) || !page.files.length) return;
  e.preventDefault(); // the browser would go back a page
  stop();
  wheel ??= { start: pos, raw: pos, trail: [], timer: 0 };
  wheel.raw += (e.deltaX * (e.deltaMode === 1 ? 16 : 1)) / stepSize();
  follow(wheel, wheel.raw, e.timeStamp);
  clearTimeout(wheel.timer);
  wheel.timer = setTimeout((time) => {
    const ended = wheel;
    wheel = null;
    letGo(ended, time, FLICK / 2);
  }, 90, e.timeStamp);
}, { passive: false });

// --- clicks and keys
const openCentre = () => openViewer(page.files, centre, page.total, goTo);

stage.addEventListener("click", (e) => {
  const el = e.target.closest(".slide");
  if (!el || dragged) return;
  const index = page.files.findIndex((item) => slides.get(item.file)?.el === el);
  if (index !== centre) goTo(index);
  else if (!e.target.closest("video[controls]")) openCentre();
});
byId("carousel-back").addEventListener("click", () => goTo(target - 1));
byId("carousel-on").addEventListener("click", () => goTo(target + 1));
byId("carousel-open").addEventListener("click", openCentre);

document.addEventListener("keydown", (e) => {
  if (!stage.offsetParent || viewer.open || e.target.closest("input, select, textarea, video")) return;
  // from where it is heading: pressing twice moves by two
  const to = { ArrowLeft: target - 1, ArrowRight: target + 1, Home: 0, End: last() }[e.key];
  if (to === undefined || e.ctrlKey || e.altKey || e.metaKey) return;
  e.preventDefault();
  goTo(to);
});

// --- contents
// The same posts as the list, in the same order. Whatever makes the list load
// (the first look, a search, a finished job) makes the carousel load too.
const chosen = () => new URLSearchParams(new FormData(filter)).toString();

async function fetchPage(offset, shown) {
  const ask = ++asked;
  try {
    const resp = await fetch(`/api/history/files?${chosen()}&offset=${offset}&shown=${shown}`);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const found = await resp.json();
    return ask === asked ? found : null; // null: a newer request is on its way
  } catch {
    showToast({ message: "Could not load the carousel. Is Ravenous still running?", level: "error" });
    return null;
  }
}

let loaded = null;
async function load() {
  stale = false;
  const wanted = chosen();
  const same = wanted === loaded;
  const found = await fetchPage(0, same ? page.posts : 0);
  if (!found) return;
  loaded = wanted;
  // new files arrive in front: stay on the one being looked at
  const looking = page.files[centre]?.file;
  const index = same ? found.files.findIndex((item) => item.file === looking) : 0;
  page = found;
  centre = Math.max(0, index);
  describe();
  jumpTo(centre);
}

async function loadMore() {
  if (!page.more || centre < last() - 2 * REACH) return;
  const current = page;
  current.more = false; // asked for
  const next = await fetchPage(current.posts, 0);
  if (!next) {
    current.more = true;
    return;
  }
  page.files.push(...next.files); // the viewer may be showing this very list
  Object.assign(page, { posts: next.posts, more: next.more });
  describe();
  paint();
}

document.addEventListener("htmx:afterSwap", (e) => {
  if (e.detail.target !== historyBody) return;
  stale = true;
  if (byId("carousel").offsetParent) load();
});

// Also fires when the carousel appears or disappears
new ResizeObserver(() => {
  width = stage.clientWidth;
  height = stage.clientHeight;
  if (!width) slides.forEach(soften);
  if (stale && byId("carousel").offsetParent) load();
  else if (width && !frame && !drag) jumpTo(centre);
}).observe(byId("carousel"));
