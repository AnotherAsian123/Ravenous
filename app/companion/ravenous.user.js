// ==UserScript==
// @name         Send to Ravenous
// @namespace    ravenous
// @version      1.0
// @description  Adds a button to posts with pictures or videos on X. It puts the post in the queue of your Ravenous server.
// @match        https://x.com/*
// @match        https://mobile.x.com/*
// @match        https://twitter.com/*
// @connect      __HOST__
// @grant        GM_xmlhttpRequest
// @noframes
// ==/UserScript==

// Served by Ravenous with its own address filled in. Install it again from
// Ravenous's settings if that address changes.
(() => {
  "use strict";

  const SERVER = "__SERVER__";
  const POST = /\/status\/(\d+)/;
  // X shows some people a new layout, so there are two ways to find most things
  const ACTIONS = '[data-testid="reply"], [data-engagement-action]';
  const MEDIA =
    '[data-testid="tweetPhoto"], [data-testid="videoPlayer"], [data-testid="videoComponent"], ' +
    'a[href*="/photo/"], a[href*="/video/"], img[src*="//pbs.twimg.com/media/"], video';
  const ICONS = {
    idle: "M12 3v11m-5-5 5 5 5-5M4 16v4h16v-4",
    busy: "M7 12h.01M12 12h.01M17 12h.01",
    done: "M5 13l5 5L20 7",
    failed: "M6 6l12 12M18 6 6 18",
  };
  const COLOURS = { idle: "#6b7f99", busy: "#6b7f99", done: "#1fa58f", failed: "#d64550" };

  const states = new Map(); // by post id, because X reuses its elements for other posts

  // --- finding posts --------------------------------------------------------------
  function postId(article) {
    const container = article.closest("[data-href]"); // new layout
    const own = [...article.querySelectorAll('a[href*="/status/"]')]
      .filter((link) => link.closest("article") === article); // not a quoted post's
    const link = own.find((a) => a.querySelector("time")) ||
      own.find((a) => /\/status\/\d+\/?$/.test(a.pathname));
    return (container?.dataset.href || link?.href || "").match(POST)?.[1];
  }

  // not a quoted post's: Ravenous fetches only the files of the post it is sent
  function hasMedia(article) {
    return [...article.querySelectorAll(MEDIA)]
      .some((el) => el.closest('article, div[role="link"]') === article);
  }

  function actionBar(article) {
    const action = [...article.querySelectorAll(ACTIONS)]
      .find((el) => el.closest("article") === article);
    const group = action?.closest('[role="group"]');
    return group && article.contains(group) ? group : action?.parentElement;
  }

  // --- the button -----------------------------------------------------------------
  function makeButton() {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "ravenous-send";
    button.title = "Send to Ravenous";
    button.setAttribute("aria-label", button.title);
    Object.assign(button.style, {
      display: "inline-flex", alignItems: "center", justifyContent: "center", flexShrink: "0",
      width: "34px", height: "34px", margin: "-7px 0 -7px 4px", padding: "0", border: "none",
      borderRadius: "50%", background: "transparent", cursor: "pointer",
    });
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    for (const [name, value] of Object.entries({
      viewBox: "0 0 24 24", width: "19", height: "19", fill: "none", stroke: "currentColor",
      "stroke-width": "2", "stroke-linecap": "round", "stroke-linejoin": "round",
    })) svg.setAttribute(name, value);
    svg.append(document.createElementNS(svg.namespaceURI, "path"));
    button.append(svg);
    return button;
  }

  function paint(button, id) {
    const state = states.get(id) || "idle";
    if (button.dataset.post === id && button.dataset.state === state) return;
    Object.assign(button.dataset, { post: id, state });
    button.style.color = COLOURS[state];
    button.querySelector("path").setAttribute("d", ICONS[state]);
  }

  // For a single post whose place in the page could not be found, for example
  // one picture filling the screen: a button in the corner.
  const corner = makeButton();
  Object.assign(corner.style, {
    position: "fixed", right: "16px", bottom: "80px", zIndex: "2147483647", margin: "0",
    width: "48px", height: "48px", background: "#344055", boxShadow: "0 4px 20px rgb(0 0 0 / .45)",
  });
  let waitingFor = null;
  let waited = 0;

  function refresh() {
    if (document.hidden) return;
    const found = new Set();
    for (const article of document.querySelectorAll("article")) {
      if (article.parentElement.closest("article")) continue; // quoted
      const id = postId(article);
      if (!id) continue; // an advertisement
      const media = hasMedia(article);
      let button = article.querySelector(".ravenous-send");
      if (!media) button?.remove();
      else if (!button) actionBar(article)?.append(button = makeButton());
      if (button) paint(button, id);
      if (button || !media) found.add(id);
    }

    const here = location.pathname.match(POST)?.[1];
    if (!here || found.has(here)) {
      waited = 0;
      corner.remove();
      return;
    }
    waited = here === waitingFor ? waited + 1 : 0;
    waitingFor = here;
    if (waited < 3) return; // the page is still loading
    paint(corner, here);
    if (!corner.isConnected) document.body.append(corner);
  }
  setInterval(refresh, 1000);
  refresh();

  // --- sending --------------------------------------------------------------------
  // On the document and before X: it would open the post, and it copies its
  // elements around without the listeners on them.
  document.addEventListener("click", (e) => {
    const button = e.target.closest?.(".ravenous-send");
    if (!button) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    const id = button.dataset.post;
    if (states.get(id) === "busy") return;
    states.set(id, "busy");
    refresh();
    send(id).then(
      ({ level, message }) => finish(id, level === "error" ? "failed" : "done", message),
      (error) => finish(id, "failed", error.message)
    );
  }, true);

  function finish(id, state, message) {
    states.set(id, state);
    refresh();
    say(message);
  }

  function send(id) {
    return new Promise((resolve, reject) => {
      const unreachable = () => reject(new Error(`Could not reach ${SERVER}. Is the server running?`));
      GM_xmlhttpRequest({
        method: "POST",
        url: `${SERVER}/api/companion`,
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        data: `text=${encodeURIComponent(`https://x.com/i/status/${id}`)}`,
        timeout: 90000,
        onload(answer) {
          try {
            resolve(JSON.parse(answer.responseText));
          } catch {
            reject(new Error(`The server answered with an error (HTTP ${answer.status}). Its log file has the details.`));
          }
        },
        onerror: unreachable,
        ontimeout: unreachable,
      });
    });
  }

  let notice = null;
  function say(message) {
    notice?.remove();
    const box = document.createElement("div");
    box.textContent = `Ravenous: ${message}`;
    box.setAttribute("role", "status");
    Object.assign(box.style, {
      position: "fixed", left: "50%", bottom: "24px", transform: "translateX(-50%)",
      zIndex: "2147483647", maxWidth: "min(28rem, 90vw)", padding: "12px 16px",
      borderRadius: "10px", background: "#344055", color: "#a6d9f7",
      font: "14px system-ui, sans-serif", boxShadow: "0 6px 24px rgb(0 0 0 / .45)",
    });
    document.body.append(box);
    notice = box;
    setTimeout(() => box.remove(), 7000);
  }
})();
