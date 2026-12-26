// Notes board: Keep-style grid of every note in the folder, plus Trash.
let notes = [];
let trashed = [];
let query = "";
let view = "notes";

$("#trashNote").textContent = `Notes in Trash go to the ${SYSTEM_TRASH} after 30 days.`;
$(".si").innerHTML = ICON.search;
$("#settingsBtn").innerHTML = ICON.settings;

let lastData = "";
async function refresh() {
  let data;
  try {
    data = await Promise.all([invoke("list_notes"), invoke("list_trash")]);
  } catch (e) {
    data = [[], trashed];
  }
  // Refreshes come often (window focus, file changes, syncs) and usually
  // change nothing: then leave the board alone.
  const key = JSON.stringify(data);
  if (key === lastData) return;
  lastData = key;
  [notes, trashed] = data;
  draw();
}
const refreshSoon = debounce(refresh, 250);

function setView(v) {
  view = v;
  document.body.dataset.view = v;
  document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("on", t.dataset.v === v));
  draw();
}
document.querySelectorAll(".tab").forEach((t) => t.addEventListener("click", () => setView(t.dataset.v)));

/** Fades out the cards that are cut off. Reads every height before changing
 * anything: doing it card by card makes the browser lay out the board each time. */
function markClipped() {
  const mds = [...document.querySelectorAll(".card .md")];
  const cut = mds.map((md) => md.scrollHeight > md.clientHeight + 2);
  mds.forEach((md, i) => md.classList.toggle("clip", cut[i]));
}
const markClippedSoon = debounce(markClipped, 100);
window.addEventListener("resize", markClippedSoon);

function drawTrash() {
  const q = query.trim().toLowerCase();
  const shown = trashed.filter((n) => !q || (n.id + "\n" + n.body).toLowerCase().includes(q));
  $("#trashGrid").replaceChildren(...shown.map(trashCard));
  requestAnimationFrame(markClipped);
  $("#trashBar").hidden = false;
  $("#emptyTrash").disabled = !trashed.length;
  $("#empty").hidden = shown.length > 0;
  $("#empty").textContent = q ? "No matching notes in Trash." : "No notes in Trash.";
}

function trashCard(n) {
  const el = document.createElement("article");
  el.className = "card trashed";
  el.dataset.c = n.color;
  const body = n.body.length > 3000 ? n.body.slice(0, 3000) : n.body;
  el.innerHTML = `
    <div class="md">${body.trim() ? render(body) : '<p style="opacity:.5">Empty note</p>'}</div>
    <footer>
      <span class="when"></span>
      <span class="acts show">
        <button data-a="restore" title="Restore">${ICON.restore}</button>
        <button data-a="forever" title="Delete forever (to the ${SYSTEM_TRASH})">${ICON.trash}</button>
      </span>
    </footer>`;
  fillPreviews(el).then(markClippedSoon); // a loaded preview can make the card taller
  el.addEventListener("click", async (e) => {
    e.preventDefault();
    const b = e.target.closest("button[data-a]");
    if (!b) return;
    if (b.dataset.a === "restore") {
      await invoke("restore_note", { id: n.id });
      toast("Note restored");
    } else if (confirm(`Delete "${n.title}" forever? It goes to the ${SYSTEM_TRASH}.`)) {
      await invoke("delete_forever", { id: n.id });
    }
    refresh();
  });
  return el;
}

$("#emptyTrash").addEventListener("click", async () => {
  if (!trashed.length) return;
  if (confirm(`Empty Trash? ${trashed.length} note(s) go to the ${SYSTEM_TRASH}.`)) {
    await invoke("empty_trash");
    refresh();
  }
});

let toastTimer;
function toast(text, actionLabel, action) {
  const t = $("#toast");
  t.replaceChildren(Object.assign(document.createElement("span"), { textContent: text }));
  if (actionLabel) {
    const b = Object.assign(document.createElement("button"), { textContent: actionLabel });
    b.onclick = async () => {
      t.hidden = true;
      await action();
      refresh();
    };
    t.appendChild(b);
  }
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 6000);
}

function draw() {
  if (dragging) return; // don't rebuild the grid mid-drag
  $("#trashBar").hidden = true;
  $("#trashGrid").replaceChildren();
  $("#trashCount").textContent = trashed.length ? trashed.length : "";
  if (view === "trash") {
    $("#pinned").replaceChildren();
    $("#grid").replaceChildren();
    $("#hPinned").hidden = $("#hOthers").hidden = true;
    return drawTrash();
  }
  const q = query.trim().toLowerCase();
  const shown = notes.filter((n) => !q || (n.id + "\n" + n.body).toLowerCase().includes(q));
  const pinned = shown.filter((n) => n.pinned);
  const others = shown.filter((n) => !n.pinned);
  $("#pinned").replaceChildren(...pinned.map(cachedCard));
  $("#grid").replaceChildren(...others.map(cachedCard));
  requestAnimationFrame(markClipped);
  // Forget cards of notes no longer shown.
  const keep = new Set(shown.map((n) => n.id));
  for (const id of cards.keys()) if (!keep.has(id)) cards.delete(id);
  $("#hPinned").hidden = !pinned.length;
  $("#hOthers").hidden = !pinned.length || !others.length;
  $("#empty").hidden = shown.length > 0;
  $("#empty").textContent = q ? "No matching notes." : "Notes you add appear here.";
}

/** Cards by note id, with what they show: a redraw keeps the cards of notes
 * that didn't change, instead of rendering every note again. */
const cards = new Map();
function cachedCard(n) {
  const sig = JSON.stringify([n.body, n.color, n.pinned, n.open, n.updated, !query.trim()]);
  const hit = cards.get(n.id);
  if (hit && hit.sig === sig) {
    hit.el._note = n;
    return hit.el;
  }
  const el = card(n);
  cards.set(n.id, { sig, el });
  return el;
}

function card(n) {
  const el = document.createElement("article");
  el._note = n; // the note's latest copy; a reused card gets the new one
  el.className = "card" + (n.open ? " open" : "") + (n.pinned ? " pinned" : "");
  el.dataset.c = n.color;
  el.dataset.id = n.id;
  el.draggable = !query.trim();
  const body = n.body.length > 4000 ? n.body.slice(0, 4000) : n.body;
  el.innerHTML = `
    <button class="pin" data-a="pin" title="${n.pinned ? "Unpin" : "Pin note"}">${ICON.pin}</button>
    <div class="md">${body.trim() ? render(body) : '<p style="opacity:.5">Empty note</p>'}</div>
    <footer>
      ${n.open ? '<span class="chip">On desktop</span>' : ""}
      <span class="when">${esc(n.updated || "")}</span>
      <span class="acts">
        <button data-a="open" title="Put on desktop">${ICON.pop}</button>
        <button data-a="color" title="Background color">${ICON.palette}</button>
        <button data-a="del" title="Delete note">${ICON.trash}</button>
      </span>
    </footer>`;
  fillPreviews(el).then(markClippedSoon); // a loaded preview can make the card taller

  // Drag to reorder (or drop into the other section to pin / unpin).
  el.addEventListener("dragstart", (e) => {
    dragging = el;
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", n.id);
    // Use a clean copy of just this card as the drag image. The browser's own
    // snapshot of a card in a column layout can pick up neighbouring cards.
    const r = el.getBoundingClientRect();
    const ghost = el.cloneNode(true);
    ghost.classList.add("drag-ghost");
    ghost.style.width = r.width + "px";
    ghost.style.height = r.height + "px";
    document.body.appendChild(ghost);
    e.dataTransfer.setDragImage(ghost, e.clientX - r.left, e.clientY - r.top);
    setTimeout(() => ghost.remove(), 0);
    requestAnimationFrame(() => {
      el.classList.add("dragging");
      document.body.classList.add("is-dragging"); // shows the Pinned drop zone
    });
  });
  el.addEventListener("dragend", finishDrag);
  el.addEventListener("dragover", (e) => {
    if (!dragging || dragging === el) return;
    e.preventDefault();
    const r = el.getBoundingClientRect();
    const before = e.clientY < r.top + r.height / 2;
    if (before ? el.previousSibling !== dragging : el.nextSibling !== dragging) {
      el.parentNode.insertBefore(dragging, before ? el : el.nextSibling);
    }
  });

  el.addEventListener("click", async (e) => {
    const n = el._note;
    if (openLink(e)) return;
    const lc = e.target.closest(".lcard");
    if (lc) {
      e.stopPropagation();
      T.opener.openUrl(lc.dataset.url).catch(() => {});
      return;
    }
    // Only the box ticks an item; a click on its text opens the note.
    const cb = e.target.closest(".cb");
    if (cb) {
      e.stopPropagation();
      const base = { body: n.body, color: n.color };
      n.body = toggleTask(n.body, +cb.closest(".task").dataset.line);
      draw();
      await invoke("save_note", { id: n.id, body: n.body, color: n.color, base });
      return;
    }
    const btn = e.target.closest("button[data-a]");
    const action = btn ? btn.dataset.a : "open";
    if (action === "open") {
      await invoke("open_sticky", { id: n.id });
    } else if (action === "pin") {
      e.stopPropagation();
      n.pinned = !n.pinned;
      draw();
      await invoke("set_pinned", { id: n.id, pinned: n.pinned });
    } else if (action === "color") {
      e.stopPropagation();
      togglePalette(el, n);
    } else if (action === "del") {
      e.stopPropagation();
      const tid = await invoke("delete_note", { id: n.id });
      refresh();
      if (tid) toast("Note moved to Trash", "Undo", () => invoke("restore_note", { id: tid }));
    }
  });
  return el;
}

let dragging = null;

for (const grid of [$("#pinned"), $("#grid")]) {
  grid.addEventListener("dragover", (e) => {
    if (!dragging) return;
    e.preventDefault();
    // Dropping on empty space in a section puts the card at its end.
    if (e.target === grid && dragging.parentNode !== grid) grid.appendChild(dragging);
  });
  grid.addEventListener("drop", (e) => e.preventDefault());
}

async function finishDrag() {
  document.body.classList.remove("is-dragging");
  if (!dragging) return;
  const el = dragging;
  dragging = null;
  el.classList.remove("dragging");
  const n = notes.find((x) => x.id === el.dataset.id);
  const nowPinned = el.parentNode.dataset.pinned === "1";
  const ids = [...document.querySelectorAll(".card")].map((c) => c.dataset.id);
  notes.sort((a, b) => ids.indexOf(a.id) - ids.indexOf(b.id));
  await invoke("set_order", { ids });
  if (n && n.pinned !== nowPinned) {
    n.pinned = nowPinned;
    await invoke("set_pinned", { id: n.id, pinned: nowPinned });
  }
  draw();
}

function togglePalette(el, n) {
  const open = $(".pal", el);
  document.querySelectorAll(".pal").forEach((p) => p.remove());
  if (open) return;
  const pal = document.createElement("div");
  pal.className = "pal";
  pal.appendChild(
    swatches(n.color, async (c) => {
      pal.remove();
      const base = { body: n.body, color: n.color };
      n.color = c;
      el.dataset.c = c;
      await invoke("save_note", { id: n.id, body: n.body, color: c, base });
    })
  );
  pal.addEventListener("click", (e) => e.stopPropagation());
  el.appendChild(pal);
}
document.addEventListener("click", () => document.querySelectorAll(".pal").forEach((p) => p.remove()));

$("#q").addEventListener("input", (e) => {
  query = e.target.value;
  draw();
});

// ---- composer ("Take a note…")
let cColor = "yellow";
const composer = $("#composer");
function drawComposerSwatches() {
  $("#cSw").replaceChildren(
    swatches(cColor, (c) => {
      cColor = c;
      composer.dataset.c = c;
      drawComposerSwatches();
      $("#cText").focus();
    })
  );
}
function openComposer() {
  $("#cCollapsed").hidden = true;
  $("#cExpanded").hidden = false;
  composer.dataset.c = cColor;
  drawComposerSwatches();
  $("#cText").focus();
}
async function closeComposer(asSticky = false) {
  const text = $("#cText").value.replace(/\s+$/, "");
  $("#cText").value = "";
  $("#cExpanded").hidden = true;
  $("#cCollapsed").hidden = false;
  delete composer.dataset.c;
  if (text.trim() || asSticky) {
    const id = await invoke("create_note", { color: cColor, body: text });
    if (asSticky) await invoke("open_sticky", { id });
  }
  cColor = "yellow";
  refresh();
}
$("#cCollapsed").addEventListener("click", openComposer);
$("#cDone").addEventListener("click", () => closeComposer(false));
$("#cSticky").addEventListener("click", () => closeComposer(true));
$("#cText").addEventListener("input", (e) => {
  e.target.style.height = "auto";
  e.target.style.height = e.target.scrollHeight + "px";
});
document.addEventListener("mousedown", (e) => {
  if (!$("#cExpanded").hidden && !composer.contains(e.target)) closeComposer(false);
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !$("#cExpanded").hidden) closeComposer(false);
  if (e.ctrlKey && e.key.toLowerCase() === "n") {
    e.preventDefault();
    invoke("new_sticky", { color: "yellow" });
  }
  if (e.ctrlKey && e.key.toLowerCase() === "f") {
    e.preventDefault();
    $("#q").focus();
  }
});

// ---- settings
$("#settingsBtn").addEventListener("click", async () => {
  const s = await invoke("get_settings");
  $("#sFolder").value = s.folder;
  $("#sTop").checked = s.on_top;
  $("#sAuto").checked = s.autostart;
  $("#sErr").hidden = true;
  $("#sUpdMsg").hidden = true;
  const info = await invoke("app_info");
  $("#sVer").textContent = `Vault Stickies ${info.version}${info.portable ? " (portable)" : ""}`;
  await loadSyncForm();
  await loadPhones();
  $("#settings").showModal();
});
$("#sSave").addEventListener("click", async (e) => {
  e.preventDefault();
  try {
    await invoke("set_settings", {
      folder: $("#sFolder").value,
      onTop: $("#sTop").checked,
      autostart: $("#sAuto").checked,
    });
    await invoke("set_sync_settings", syncFormValues());
    $("#settings").close();
    loadSync();
    refresh();
  } catch (err) {
    $("#sErr").textContent = String(err);
    $("#sErr").hidden = false;
  }
});

// ---- built-in sync settings (WebDAV / S3, Remotely Sync compatible)
let syncForm = null; // what get_sync_settings returned
const secretClears = new Set();
const SYNC_FIELDS = {
  webdav_url: "#yUrl", webdav_user: "#yUser", remote_dir: "#yDir",
  s3_endpoint: "#yEndpoint", s3_region: "#yRegion", s3_bucket: "#yBucket", s3_key_id: "#yKeyId",
  vault_path: "#yVaultPath", device: "#yDevice", e2e_method: "#yMethod",
};
function showSyncFields() {
  const b = $("#yBackend").value;
  $("#yWebdav").hidden = b !== "webdav";
  $("#yS3").hidden = b !== "s3";
  $("#yCommon").hidden = !b;
  const p = syncForm ? syncForm.place : null;
  $("#yHint").textContent = !b
    ? "Syncs through Obsidian when the bridge plugin is installed there."
    : p && p.in_vault
      ? `Same server, folder and password as Remotely Save (or Sync) in “${p.vault_name}”, and Obsidian keeps syncing too.`
      : `These notes aren't in an Obsidian vault: they sync to “${p ? p.vault_name : "Vault Stickies"}/${p ? p.vault_path : "Sticky"}”. Use the same settings on your phone.`;
}
function drawSecret(input, name) {
  const saved = syncForm && syncForm.saved[name] && !secretClears.has(name);
  input.placeholder = saved ? "Saved (type to change)" : "";
  const rm = document.querySelector(`[data-clear="${name}"]`);
  if (rm) rm.hidden = !saved;
}
async function loadSyncForm() {
  syncForm = await invoke("get_sync_settings");
  secretClears.clear();
  const c = syncForm.settings;
  $("#yBackend").value = c.backend || "";
  for (const [k, sel] of Object.entries(SYNC_FIELDS)) $(sel).value = c[k] || "";
  // Saved before the method was a setting: a password meant Remotely Sync's method.
  if (!$("#yMethod").value) $("#yMethod").value = syncForm && syncForm.saved.e2e_password ? "openssl-base64" : "rclone-base64";
  $("#yPathStyle").checked = !!c.s3_path_style;
  $("#yPoll").value = c.poll_secs || "";
  $("#yDir").placeholder = syncForm.place.vault_name;
  $("#yVaultPath").placeholder = syncForm.place.vault_path || "(the vault's top folder)";
  $("#yDevice").placeholder = syncForm.device;
  document.querySelectorAll("[data-secret]").forEach((i) => { i.value = ""; drawSecret(i, i.dataset.secret); });
  $("#yImportBox").hidden = true;
  $("#yImportRow").hidden = false;
  $("#yMsg").hidden = true;
  showSyncFields();
}
function syncFormValues() {
  const settings = { backend: $("#yBackend").value, s3_path_style: $("#yPathStyle").checked, poll_secs: Number($("#yPoll").value) || 0 };
  for (const [k, sel] of Object.entries(SYNC_FIELDS)) settings[k] = $(sel).value.trim();
  const secrets = {};
  document.querySelectorAll("[data-secret]").forEach((i) => {
    const name = i.dataset.secret;
    if (i.value) secrets[name] = i.value; // typed: save it
    else if (secretClears.has(name)) secrets[name] = ""; // removed
    // else: keep the saved one
  });
  return { settings, secrets };
}
function syncMsg(text, kind) {
  const m = $("#yMsg");
  m.hidden = !text;
  m.textContent = text || "";
  m.className = `upd-msg ${kind || ""}`;
}
$("#yBackend").addEventListener("change", () => { showSyncFields(); syncMsg(""); });
document.querySelectorAll("[data-clear]").forEach((b) => b.addEventListener("click", (e) => {
  e.preventDefault();
  const name = b.dataset.clear;
  secretClears.add(name);
  const input = document.querySelector(`[data-secret="${name}"]`);
  input.value = "";
  drawSecret(input, name);
}));
$("#yImport").addEventListener("click", () => {
  $("#yImportBox").hidden = false;
  $("#yImportRow").hidden = true;
  $("#yLink").value = "";
  $("#yLink").focus();
});
$("#yLinkCancel").addEventListener("click", () => { $("#yImportBox").hidden = true; $("#yImportRow").hidden = false; });
$("#yLinkGo").addEventListener("click", async () => {
  try {
    const r = await invoke("import_sync_link", { link: $("#yLink").value, form: syncFormValues().settings });
    const c = r.settings;
    $("#yBackend").value = c.backend;
    for (const [k, sel] of Object.entries(SYNC_FIELDS)) $(sel).value = c[k] || "";
    // Saved before the method was a setting: a password meant Remotely Sync's method.
    if (!$("#yMethod").value) $("#yMethod").value = syncForm && syncForm.saved.e2e_password ? "openssl-base64" : "rclone-base64";
    $("#yPathStyle").checked = !!c.s3_path_style;
    const fill = (sel, name) => {
      const v = r.secrets[name];
      if (v == null) return;
      $(sel).value = v;
      if (v === "") secretClears.add(name); else secretClears.delete(name);
      drawSecret($(sel), name);
    };
    fill("#yPass", "webdav_password");
    fill("#ySecret", "s3_secret");
    fill("#yE2e", "e2e_password");
    $("#yImportBox").hidden = true;
    $("#yImportRow").hidden = false;
    showSyncFields();
    syncMsg(["Filled in from the plugin.", ...r.warnings, r.warnings.length ? "" : "Test the connection, then Save."].join(" ").trim(), "ok");
  } catch (err) {
    syncMsg(String(err), "bad");
  }
});
$("#yTest").addEventListener("click", async () => {
  syncMsg("Connecting…");
  try {
    syncMsg(await invoke("test_sync", syncFormValues()), "ok");
  } catch (err) {
    syncMsg(String(err), "bad");
  }
});

// ---- phones (direct sync over the local network)
let pairing = false;
function phoneMsg(text, kind) {
  const m = $("#pMsg");
  m.hidden = !text;
  m.textContent = text || "";
  m.className = `upd-msg ${kind || ""}`;
}
function drawPhones(p) {
  if (!p) return;
  $("#pOn").checked = p.enabled;
  $("#pBody").hidden = !p.enabled;
  if (p.error) phoneMsg(p.error, "bad");
  else if (p.enabled && !p.addrs.length) phoneMsg("This computer isn't on a local network right now.", "bad");
  else phoneMsg(p.enabled && p.running ? `Listening on ${p.addrs.join(", ")}.${IS_WINDOWS ? " Windows may ask to allow Vault Stickies on private networks: allow it." : ""}` : "");
  const list = $("#pList");
  list.textContent = "";
  for (const d of p.devices) {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "pname";
    name.textContent = d.name;
    const seen = document.createElement("span");
    seen.className = "pseen";
    seen.textContent = d.waiting ? "waiting to pair…" : `last seen ${ago(d.last_seen)}`;
    const rm = document.createElement("button");
    rm.type = "button";
    rm.className = "link-btn";
    rm.textContent = "Unpair";
    rm.addEventListener("click", async () => drawPhones(await invoke("unpair_phone", { id: d.id })));
    li.append(name, seen, rm);
    list.append(li);
  }
  if (pairing && p.devices.some((d) => !d.waiting && d.last_seen > pairing)) {
    $("#pQrMsg").textContent = "Paired. You can close this.";
  }
}
async function loadPhones() {
  $("#pQr").hidden = true;
  pairing = false;
  drawPhones(await invoke("get_phones"));
}
$("#pOn").addEventListener("change", async () => {
  drawPhones(await invoke("set_phones_enabled", { enabled: $("#pOn").checked }));
  if (!$("#pOn").checked) $("#pQr").hidden = true;
});
$("#pPair").addEventListener("click", async () => {
  try {
    const r = await invoke("pair_phone");
    $("#pQrImg").innerHTML = r.svg;
    $("#pQr").dataset.link = r.link;
    $("#pQrMsg").textContent = "Waiting for the phone… The code works for 15 minutes.";
    $("#pQr").hidden = false;
    pairing = Date.now() - 1000;
    drawPhones(await invoke("get_phones"));
  } catch (err) {
    phoneMsg(String(err), "bad");
  }
});
$("#pCopy").addEventListener("click", () => navigator.clipboard.writeText($("#pQr").dataset.link || ""));
$("#pDone").addEventListener("click", () => { $("#pQr").hidden = true; pairing = false; });
listen("phones-changed", async () => { if ($("#settings").open) drawPhones(await invoke("get_phones")); });

// ---- the Sync button: built-in sync, or Obsidian (Vault Stickies Bridge + Remotely Sync)
const syncBtn = $("#syncBtn");
$(".sync-ic").innerHTML = ICON.sync;
let syncState = null;
let syncAsked = 0;
function ago(ms) {
  const s = Math.round((Date.now() - ms) / 1000);
  if (s < 45) return "just now";
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} h ago`;
  return `on ${new Date(ms).toLocaleDateString()}`;
}
function drawSync() {
  const s = syncState;
  syncBtn.hidden = !s;
  if (!s) return;
  const fresh = (t) => t && t > syncAsked;
  if (syncAsked && (fresh(s.last_ok) || fresh(s.last_error) || Date.now() - syncAsked > 90000)) syncAsked = 0;
  const running = s.syncing && Date.now() - (s.updated || 0) < 5 * 60000;
  const busy = running || !!syncAsked;
  const failed = s.last_error && (!s.last_ok || s.last_error > s.last_ok);
  syncBtn.classList.toggle("busy", busy);
  syncBtn.classList.toggle("bad", !busy && !!failed);
  $("#syncTxt").textContent = busy
    ? "Syncing…"
    : failed
      ? `Sync failed ${ago(s.last_error)}`
      : s.last_ok
        ? `Synced ${ago(s.last_ok)}`
        : "Sync";
  const app = s.source === "app";
  syncBtn.title =
    (failed && s.message ? `${s.message}\n` : "") +
    (s.last_ok ? `Last synced ${new Date(s.last_ok).toLocaleString()}. ` : "") +
    (app ? "Click to sync now." : "Click to sync with Obsidian now.") +
    (!failed && s.message ? `\n${s.message}` : "");
}
async function loadSync() {
  try {
    syncState = await invoke("sync_status");
  } catch (_) {
    syncState = null;
  }
  drawSync();
}
syncBtn.addEventListener("click", async () => {
  syncAsked = Date.now();
  drawSync();
  try {
    await invoke("request_sync");
  } catch (err) {
    syncAsked = 0;
    drawSync();
    toast(String(err));
  }
});
listen("sync-status", loadSync);
window.addEventListener("focus", loadSync);
setInterval(drawSync, 30000);
loadSync();

// ---- updates
function updateLabel(u) {
  return u.portable ? "Download" : "Install and restart";
}
async function installUpdate(msgEl) {
  if (msgEl) msgEl.textContent = "Downloading update…";
  try {
    await invoke("install_update");
  } catch (err) {
    if (msgEl) msgEl.textContent = `Update failed: ${err}`;
    else toast(`Update failed: ${err}`);
  }
}
$("#sUpd").addEventListener("click", async () => {
  const m = $("#sUpdMsg");
  m.hidden = false;
  m.textContent = "Checking…";
  try {
    const u = await invoke("check_update");
    if (!u) return (m.textContent = "You're on the latest version.");
    m.textContent = `Version ${u.version} is available.`;
    const b = Object.assign(document.createElement("button"), { type: "button", className: "text-btn", textContent: updateLabel(u) });
    b.onclick = () => installUpdate(m);
    m.appendChild(b);
  } catch (err) {
    m.textContent = `Couldn't check for updates: ${err}`;
  }
});
listen("update-available", (e) => {
  const u = e.payload;
  toast(`Vault Stickies ${u.version} is available`, updateLabel(u), () => installUpdate());
});

listen("notes-changed", refreshSoon);
listen("stickies-changed", refreshSoon);
window.addEventListener("focus", refreshSoon);
refresh();
