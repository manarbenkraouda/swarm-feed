"use strict";
for (const opener of document.querySelectorAll("[data-dialog]")) {
  const dialog = document.getElementById(opener.dataset.dialog);
  opener.addEventListener("click", () => {
    dialog.showModal();
    dialog.querySelector(".search, input:not([type=hidden])")?.focus();
  });
  dialog.addEventListener("click", e => {
    if (e.target === dialog && e.clientY < dialog.getBoundingClientRect().top) dialog.close();
  });
}
for (const search of document.querySelectorAll(".search")) {
  search.addEventListener("input", () => {
    const term = search.value.toLowerCase().trim().replace(/^@/, "");
    for (const row of search.parentNode.querySelectorAll("[data-filter]")) {
      row.hidden = !row.dataset.filter.toLowerCase().includes(term);
    }
  });
}
const copy = document.getElementById("copy-key");
copy?.addEventListener("click", async () => {
  const key = document.getElementById("secret");
  try {
    await navigator.clipboard.writeText(key.textContent);
    copy.textContent = "Copied";
  } catch {
    const range = document.createRange();
    range.selectNodeContents(key);
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    copy.textContent = "Key selected — copy manually";
  }
});
const clock = new Intl.DateTimeFormat(undefined, {hour:"numeric", minute:"2-digit"});
const date = new Intl.DateTimeFormat(undefined, {month:"short",day:"numeric",year:"numeric"});
function localTimes(timeline) {
  const now = new Date();
  for (const day of timeline.querySelectorAll("[data-day]")) day.remove();
  let prev;
  for (const tag of timeline.querySelectorAll("time")) {
    const value = new Date(tag.dateTime);
    const same = value.toDateString() === now.toDateString();
    const chat = timeline.classList.contains("chat");
    tag.title = value.toLocaleString();
    tag.textContent = (chat || same ? "" : date.format(value) + " · ") + clock.format(value);
    if (chat && prev !== value.toDateString()) {
      const label = document.createElement("div");
      label.className = "day";
      label.dataset.day = tag.dateTime;
      label.textContent = same ? "Today" : date.format(value);
      const article = tag.closest("article");
      article.before(label);
    }
    prev = value.toDateString();
  }
}
let timeline = document.getElementById("timeline");
const scrollBox = document.getElementById("scroll");
const updates = document.getElementById("updates");
if (timeline) {
  const isChat = timeline.classList.contains("chat");
  const url = timeline.dataset.refresh;
  let previous = timeline.outerHTML;
  let pending;
  localTimes(timeline);
  const position = () => {
    const target = document.querySelector("article:target");
    if (target) target.scrollIntoView({block:"center"});
    else if (isChat && url) scrollBox.scrollTop = scrollBox.scrollHeight;
  };
  position();
  document.fonts.ready.then(position);
  function show() {
    if (!pending) return;
    previous = pending.outerHTML;
    localTimes(pending);
    timeline.replaceWith(pending);
    timeline = pending;
    pending = null;
    updates.hidden = true;
    scrollBox.scrollTop = isChat ? scrollBox.scrollHeight : 0;
  }
  updates.addEventListener("click", show);
  async function refresh() {
    try {
      if (document.hidden || document.querySelector("dialog[open]")) return;
      const response = await fetch(url, {cache:"no-store"});
      if (response.status === 401) { location.reload(); return; }
      if (!response.ok) return;
      const doc = new DOMParser().parseFromString(await response.text(), "text/html");
      const next = doc.getElementById("timeline");
      if (!next || next.outerHTML === previous) {
        pending = null;
        updates.hidden = true;
        return;
      }
      pending = next;
      const atEdge = isChat ? scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight < 36 : scrollBox.scrollTop < 10;
      if (atEdge && !timeline.contains(document.activeElement) && window.getSelection().isCollapsed) show();
      else {
        updates.textContent = isChat ? "Chat updated ↓" : "Feed updated ↑";
        updates.hidden = false;
      }
    } catch { /* Leave the last successful view in place while offline. */ }
    finally { setTimeout(refresh, 5000); }
  }
  if (url) setTimeout(refresh, 5000);
}
