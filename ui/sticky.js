// One sticky window = one note file, edited in place like Keep / Sticky Notes.
// The editor is a contenteditable div with one <div class="ln"> per Markdown
// line: plain, heading, bullet, checklist item, divider or link card.
const win = T.window.getCurrentWindow();
const ed = $("#editor");
const src = $("#src");
let id = null;
let note = null;
let base = null; // the text and color this editor started from, sent with each save
let dirty = false;
let collapsed = false;
let source = false; // raw Markdown mode
let saving = Promise.resolve();
let pending = 0; // saves not finished yet
let saves = 0; // saves started

$("#add").innerHTML = ICON.plus;
$("#pin").innerHTML = ICON.pin;
$("#min").innerHTML = ICON.min;
$("#more").innerHTML = ICON.more;
$("#close").innerHTML = ICON.x;
document.querySelectorAll(".ic[data-i]").forEach((el) => (el.innerHTML = ICON[el.dataset.i]));

// ------------------------------------------------------------ Markdown <-> editor

const HR_LINE = /^\s*(---|\*\*\*|___)\s*$/;

function editInline(s) {
  const keep = (raw, html) => `<span class="wl" data-raw="${raw}" data-txt="${html}">${html}</span>`;
  return esc(s)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+?)\*\*/g, "<b>$1</b>")
    .replace(/~~([^~]+?)~~/g, "<s>$1</s>")
    .replace(/==([^=]+?)==/g, "<mark>$1</mark>")
    .replace(/(^|[^*\w/])\*([^*\s](?:[^*]*?[^*\s])?)\*(?![*\w])/g, "$1<i>$2</i>")
    .replace(/\[\[([^\]|]+)\|([^\]]+)\]\]/g, (m, _a, b) => keep(m, b))
    .replace(/\[\[([^\]]+)\]\]/g, (m, a) => keep(m, a))
    .replace(/\[([^\]]+)\]\((https?:[^)\s]+)\)/g, '<a href="$2">$1</a>')
    .replace(/(^|[\s(])(https?:\/\/[^\s<)]+)/g, '$1<a href="$2">$2</a>');
}

function lineHTML(cls, ind, inner, marker) {
  let style = ind ? ` style="margin-left:${ind * 8}px" data-ind="${ind}"` : "";
  if (marker && marker !== "-") style += ` data-m="${marker}"`;
  const cb = cls.startsWith("task") ? '<span class="cb" contenteditable="false"></span>' : "";
  return `<div class="ln${cls ? " " + cls : ""}"${style}>${cb}${inner || "<br>"}</div>`;
}

function linkLineHTML(raw, url, title) {
  return `<div class="ln link" contenteditable="false" data-raw="${esc(raw)}">${linkCardHTML(url, title)}<button class="lx" title="Remove link">${ICON.x}</button></div>`;
}

function hrLineHTML(raw) {
  return `<div class="ln hr" contenteditable="false" data-raw="${esc(raw || "---")}"><hr></div>`;
}

function toEditor(body) {
  const lines = body.split("\n");
  return doneLastLines(lines)
    .map((i) => {
      const ln = lines[i];
      let m;
      const link = linkOnly(ln);
      if (link) return linkLineHTML(ln, link.url, link.title);
      if (HR_LINE.test(ln)) return hrLineHTML(ln);
      if ((m = ln.match(/^(\s*)([-*+]) \[( |x|X)\] ?(.*)$/)))
        return lineHTML(m[3] === " " ? "task" : "task done", m[1].length, editInline(m[4]), m[2]);
      if ((m = ln.match(/^(\s*)([-*+]) (.*)$/))) return lineHTML("bul", m[1].length, editInline(m[3]), m[2]);
      if ((m = ln.match(/^(#{1,3}) (.*)$/))) return lineHTML("h" + m[1].length, 0, editInline(m[2]));
      return lineHTML("", 0, editInline(ln));
    })
    .join("");
}

function wrapMark(mark, inner) {
  const m = inner.match(/^(\s*)([\s\S]*?)(\s*)$/);
  return m[2] ? `${m[1]}${mark}${m[2]}${mark}${m[3]}` : inner;
}

function serInline(node) {
  let s = "";
  for (const n of node.childNodes) {
    if (n.nodeType === 3) {
      s += n.nodeValue.replace(/ /g, " ").replace(/​/g, "");
      continue;
    }
    if (n.nodeType !== 1 || n.classList.contains("cb") || n.tagName === "BR") continue;
    if (n.dataset.raw && n.textContent === n.dataset.txt) {
      s += n.dataset.raw;
      continue;
    }
    const inner = serInline(n);
    const w = n.style && n.style.fontWeight;
    switch (n.tagName) {
      case "B": case "STRONG": s += wrapMark("**", inner); break;
      case "I": case "EM": s += wrapMark("*", inner); break;
      case "S": case "STRIKE": case "DEL": s += wrapMark("~~", inner); break;
      case "MARK": s += wrapMark("==", inner); break;
      case "CODE": s += inner ? "`" + inner + "`" : ""; break;
      case "A": {
        const href = n.getAttribute("href") || "";
        s += inner === href || !href ? inner : `[${inner}](${href})`;
        break;
      }
      case "DIV": case "P": s += (s ? " " : "") + inner; break;
      default: s += w === "bold" || +w >= 600 ? wrapMark("**", inner) : inner;
    }
  }
  return s;
}

function kindOf(div) {
  for (const k of ["link", "hr", "task", "bul", "h1", "h2", "h3"]) if (div.classList.contains(k)) return k;
  return "p";
}

function serializeEditor() {
  normalize();
  return [...ed.children]
    .map((div) => {
      const ind = " ".repeat(+div.dataset.ind || 0);
      const mk = div.dataset.m || "-";
      switch (kindOf(div)) {
        case "link": return div.dataset.raw;
        case "hr": return div.dataset.raw || "---";
      }
      const t = serInline(div);
      switch (kindOf(div)) {
        case "task": return `${ind}${mk} [${div.classList.contains("done") ? "x" : " "}] ${t}`;
        case "bul": return `${ind}${mk} ${t}`;
        case "h1": return "# " + t;
        case "h2": return "## " + t;
        case "h3": return "### " + t;
        default: return t;
      }
    })
    .join("\n")
    .replace(/\s+$/, "");
}

function serialize() {
  return source ? src.value.replace(/\s+$/, "") : serializeEditor();
}

/** Keeps the editor as a flat list of line divs, each task line led by its checkbox. */
function normalize() {
  let wrap = null;
  for (const n of [...ed.childNodes]) {
    if (n.nodeType === 1 && (n.tagName === "DIV" || n.tagName === "P")) {
      wrap = null;
      n.classList.add("ln");
      continue;
    }
    if (n.nodeType === 3 && !n.nodeValue.trim() && !wrap) {
      n.remove();
      continue;
    }
    if (!wrap) {
      wrap = document.createElement("div");
      wrap.className = "ln";
      ed.insertBefore(wrap, n);
    }
    wrap.appendChild(n);
  }
  for (const div of ed.children) {
    const kind = kindOf(div);
    if (kind === "link" || kind === "hr") continue;
    const isTask = kind === "task";
    div.querySelectorAll(".cb").forEach((c) => {
      if (!isTask || c !== div.firstChild) c.remove();
    });
    if (isTask && !(div.firstChild && div.firstChild.classList && div.firstChild.classList.contains("cb"))) {
      const c = document.createElement("span");
      c.className = "cb";
      c.contentEditable = "false";
      div.insertBefore(c, div.firstChild);
    }
    if (!div.textContent && !div.querySelector("br")) div.appendChild(document.createElement("br"));
  }
  // Always leave a text line at the end so you can type after a card or divider.
  const last = ed.lastElementChild;
  if (!last || kindOf(last) === "link" || kindOf(last) === "hr") {
    ed.insertAdjacentHTML("beforeend", '<div class="ln"><br></div>');
  }
  ed.classList.toggle(
    "empty",
    ed.children.length === 1 && kindOf(ed.firstElementChild) === "p" && !ed.textContent.trim()
  );
}

// ------------------------------------------------------------ caret helpers

function currentLine(node) {
  let n = node || (getSelection().rangeCount ? getSelection().anchorNode : null);
  if (n === ed) return ed.children[Math.min(getSelection().anchorOffset, ed.children.length - 1)] || null;
  while (n && n.parentNode !== ed) n = n.parentNode;
  return n && n.nodeType === 1 ? n : null;
}

function selectedLines() {
  const s = getSelection();
  if (!s.rangeCount) return [];
  const r = s.getRangeAt(0);
  const a = currentLine(r.startContainer);
  const b = currentLine(r.endContainer);
  const all = [...ed.children];
  const i = all.indexOf(a);
  const j = all.indexOf(b);
  if (i < 0) return [];
  return all.slice(i, (j < 0 ? i : j) + 1);
}

function placeCaret(node, offset) {
  const r = document.createRange();
  r.setStart(node, offset);
  r.collapse(true);
  const s = getSelection();
  s.removeAllRanges();
  s.addRange(r);
}

function caretToLineStart(line) {
  const idx = line.firstChild && line.firstChild.classList && line.firstChild.classList.contains("cb") ? 1 : 0;
  placeCaret(line, Math.min(idx, line.childNodes.length));
}

function textBeforeCaret(line) {
  const s = getSelection();
  if (!s.rangeCount || !line) return "";
  const r = document.createRange();
  r.setStart(line, 0);
  r.setEnd(s.anchorNode, s.anchorOffset);
  return r.toString().replace(/​/g, "").replace(/ /g, " ");
}

function atLineStart(line) {
  return getSelection().isCollapsed && textBeforeCaret(line) === "";
}

function setKind(line, kind) {
  line.classList.remove("task", "done", "bul", "h1", "h2", "h3");
  if (kind !== "p") line.classList.add(kind);
  normalize();
}

/** Deletes the first `n` characters of a line's text (used to remove typed shortcuts). */
function deleteLeading(line, n) {
  const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
  let left = n;
  let t;
  while (left > 0 && (t = walker.nextNode())) {
    const take = Math.min(left, t.nodeValue.length);
    t.nodeValue = t.nodeValue.slice(take);
    left -= take;
  }
}

function newLineAfter(line, kind = "p") {
  const next = document.createElement("div");
  next.className = "ln" + (kind === "p" ? "" : " " + kind);
  next.innerHTML = "<br>";
  line.after(next);
  normalize();
  caretToLineStart(next);
  return next;
}

function changed() {
  normalize();
  dirty = true;
  saveSoon();
}

// ------------------------------------------------------------ load and save

async function load() {
  id = await invoke("my_note");
  if (!id) return;
  note = await invoke("get_note", { id });
  if (!note) return win.close();
  base = { body: note.body, color: note.color };
  show(true);
  if (!note.body.trim()) ed.focus();
}

function show(content) {
  document.body.dataset.c = note.color;
  document.body.classList.toggle("pinned", !!note.pinned);
  document.title = note.title;
  $("#ttl").textContent = note.title;
  $("#pin").title = note.pinned ? "Unpin" : "Pin: keep on top and first on the board";
  if (content) {
    if (source) src.value = note.body;
    else {
      ed.innerHTML = toEditor(note.body);
      normalize();
      fillPreviews(ed, onPreview);
    }
  }
}

// A freshly pasted bare link is saved as [Page title](url) once its title is known.
function onPreview(card, p) {
  const line = card.closest(".ln.link");
  if (!line || !line.dataset.fresh || !p.title) return;
  delete line.dataset.fresh;
  line.dataset.raw = `[${p.title.replace(/[[\]]/g, "")}](${card.dataset.url})`;
  changed();
}

function save(finalize = false) {
  dirty = false;
  const body = serialize();
  const color = note.color;
  note.body = body;
  pending++;
  saves++;
  saving = saving.then(async () => {
    let r = null;
    try {
      r = await invoke("save_note", { id, body, color, base, finalize });
      id = r.id;
      // What this editor holds is now in the file, perhaps merged with an edit
      // made elsewhere. The next save compares with what was sent here, until
      // the merged text is shown.
      base = { body, color };
    } catch (e) {
      dirty = true; // not saved: keep it, and try again with the next edit
      console.error(e);
    }
    pending--;
    if (r && (!sameText(r.body, body) || r.color !== color)) adopt(r);
  });
  return saving;
}

/** Empty lines around a note's text aren't kept in its file. */
function sameText(a, b) {
  const tidy = (s) => s.replace(/^\n+/, "").trimEnd();
  return tidy(a) === tidy(b);
}

/** Shows a version of the note changed elsewhere, unless there is newer typing here (its save merges the two). */
function adopt(n) {
  if (dirty || pending || composing || slash) return;
  const bodyChanged = !sameText(n.body, base.body);
  note = { ...note, ...n };
  base = { body: n.body, color: n.color };
  if (bodyChanged) keepCaret(() => show(true));
  else show(false);
}

/** Runs `redraw`, then puts the caret back on the same line of text. */
function keepCaret(redraw) {
  if (document.activeElement === src) {
    const at = src.selectionStart;
    redraw();
    src.setSelectionRange(at, at);
    return;
  }
  const line = document.activeElement === ed ? currentLine() : null;
  if (!line) return redraw();
  const top = ed.scrollTop;
  const lines = () => [...ed.children];
  const text = line.textContent;
  const nth = lines().slice(0, lines().indexOf(line)).filter((l) => l.textContent === text).length;
  const index = lines().indexOf(line);
  const offset = textBeforeCaret(line).length;
  redraw();
  const same = lines().filter((l) => l.textContent === text);
  const next = same[Math.min(nth, same.length - 1)] || lines()[Math.min(index, lines().length - 1)];
  const walker = document.createTreeWalker(next, NodeFilter.SHOW_TEXT);
  let left = offset;
  let t;
  let last = null;
  while ((t = walker.nextNode())) {
    last = t;
    if (left <= t.nodeValue.length) break;
    left -= t.nodeValue.length;
  }
  if (last) placeCaret(last, Math.min(left, last.nodeValue.length));
  else caretToLineStart(next);
  ed.scrollTop = top;
}
const saveSoon = debounce(() => dirty && save(false), 600);

// ------------------------------------------------------------ editing

let composing = false; // an input method is in the middle of a word
for (const el of [ed, src]) {
  el.addEventListener("compositionstart", () => (composing = true));
  el.addEventListener("compositionend", () => (composing = false));
  el.addEventListener("focus", () => document.body.classList.add("editing"));
  el.addEventListener("blur", () => {
    setTimeout(() => {
      if (document.activeElement === ed || document.activeElement === src) return;
      document.body.classList.remove("editing");
      closeSlash();
      const needsName = id && id.startsWith("Sticky 20") && serialize().trim();
      if (dirty || needsName) save(true);
    }, 150);
  });
}
src.addEventListener("input", () => {
  dirty = true;
  saveSoon();
});

ed.addEventListener("input", (e) => {
  if (e.inputType === "insertText" && e.data) liveMarkdown(e.data);
  normalize();
  dirty = true;
  saveSoon();
  updateSlash();
});

/** Moves ticked items below the ones still to do, keeping the caret. */
function sortDone() {
  const divs = [...ed.children];
  const order = doneLast(divs.length, (i) => {
    const k = kindOf(divs[i]);
    const ind = +divs[i].dataset.ind || 0;
    if (k === "task") return { ind, done: divs[i].classList.contains("done") };
    return k === "bul" ? { ind } : null;
  });
  if (order.every((x, i) => x === i)) return;
  const s = getSelection();
  const r = s.rangeCount && ed.contains(s.anchorNode) ? s.getRangeAt(0).cloneRange() : null;
  const at = r && [r.startContainer, r.startOffset, r.endContainer, r.endOffset];
  ed.append(...order.map((i) => divs[i]));
  if (at) s.setBaseAndExtent(...at);
}

// Checkboxes toggle on click; link cards open; their × removes them.
ed.addEventListener("mousedown", (e) => {
  const cb = e.target.closest(".cb");
  if (cb) {
    e.preventDefault();
    cb.parentElement.classList.toggle("done");
    sortDone();
    changed();
    return;
  }
  const lx = e.target.closest(".lx");
  if (lx) {
    e.preventDefault();
    lx.closest(".ln").remove();
    changed();
    return;
  }
  const card = e.target.closest(".lcard");
  if (card) {
    e.preventDefault();
    T.opener.openUrl(card.dataset.url).catch(() => {});
  }
});

// Inline links open with Ctrl+click (a plain click places the caret).
ed.addEventListener("click", (e) => {
  if (e.ctrlKey) openLink(e);
});
ed.addEventListener("mouseover", (e) => {
  const a = e.target.closest("a");
  if (a) a.title = "Ctrl+click to open";
});

ed.addEventListener("keydown", (e) => {
  if (slashKey(e)) return;
  const line = currentLine();
  if (e.key === "Enter") {
    e.preventDefault();
    splitLine();
    return;
  }
  if (e.key === "Backspace" && line && ["task", "bul", "h1", "h2", "h3"].includes(kindOf(line)) && atLineStart(line)) {
    e.preventDefault(); // first Backspace drops the checkbox/bullet/heading, like Keep
    setKind(line, "p");
    caretToLineStart(line);
    changed();
    return;
  }
  if (e.key === "Backspace" && line && atLineStart(line)) {
    const prev = line.previousElementSibling;
    if (prev && (kindOf(prev) === "link" || kindOf(prev) === "hr")) {
      e.preventDefault(); // remove the card/divider above in one go
      prev.remove();
      changed();
      return;
    }
  }
  if (e.key === "Tab" && line && (kindOf(line) === "task" || kindOf(line) === "bul")) {
    e.preventDefault();
    const ind = Math.max(0, (+line.dataset.ind || 0) + (e.shiftKey ? -2 : 2));
    line.dataset.ind = ind;
    line.style.marginLeft = ind * 8 + "px";
    changed();
  }
});

function splitLine() {
  const s = getSelection();
  if (!s.rangeCount) return;
  const r = s.getRangeAt(0);
  if (!r.collapsed) r.deleteContents();
  const line = currentLine(r.startContainer);
  if (!line) return;
  const kind = kindOf(line);
  if (kind === "link" || kind === "hr") {
    newLineAfter(line);
    changed();
    return;
  }
  if ((kind === "task" || kind === "bul") && !serInline(line).trim()) {
    setKind(line, "p"); // Enter on an empty item ends the list
    caretToLineStart(line);
    changed();
    return;
  }
  const tail = document.createRange();
  tail.setStart(r.startContainer, r.startOffset);
  tail.setEnd(line, line.childNodes.length);
  const frag = tail.extractContents();
  const next = document.createElement("div");
  next.className = "ln" + (kind === "task" ? " task" : kind === "bul" ? " bul" : "");
  if (line.dataset.m) next.dataset.m = line.dataset.m;
  if (line.dataset.ind) {
    next.dataset.ind = line.dataset.ind;
    next.style.marginLeft = line.style.marginLeft;
  }
  next.appendChild(frag);
  next.querySelectorAll(".cb").forEach((c) => c.remove());
  line.after(next);
  normalize();
  caretToLineStart(next);
  next.scrollIntoView({ block: "nearest" });
  changed();
}

function insertLinkCard(url) {
  const line = currentLine() || ed.lastElementChild;
  const html = linkLineHTML(url, url, "");
  let card;
  if (line && kindOf(line) === "p" && !serInline(line).trim()) {
    line.insertAdjacentHTML("afterend", html);
    card = line.nextElementSibling;
    line.remove();
  } else if (line) {
    line.insertAdjacentHTML("afterend", html);
    card = line.nextElementSibling;
  } else {
    ed.insertAdjacentHTML("beforeend", html);
    card = ed.lastElementChild;
  }
  card.dataset.fresh = "1";
  const after = card.nextElementSibling && kindOf(card.nextElementSibling) === "p" ? card.nextElementSibling : newLineAfter(card);
  normalize();
  caretToLineStart(after);
  fillPreviews(ed, onPreview);
  changed();
}

ed.addEventListener("paste", (e) => {
  e.preventDefault();
  const text = (e.clipboardData.getData("text/plain") || "").replace(/\r\n/g, "\n");
  const single = text.trim();
  if (/^https?:\/\/\S+$/.test(single)) {
    insertLinkCard(single);
    return;
  }
  text.split("\n").forEach((part, i) => {
    if (i) splitLine();
    if (part) document.execCommand("insertText", false, part);
  });
  changed();
});

// ------------------------------------------------------------ live Markdown

const INLINE_RULES = [
  [/(\*\*|__)([^*_\s](?:[^*_]*?[^*_\s])?)\1$/, "B"],
  [/~~([^~\s](?:[^~]*?[^~\s])?)~~$/, "S"],
  [/==([^=\s](?:[^=]*?[^=\s])?)==$/, "MARK"],
  [/`([^`]+)`$/, "CODE"],
  [/(?:^|[^*\w])\*([^*\s](?:[^*]*?[^*\s])?)\*$/, "I"],
];

function liveMarkdown(typed) {
  const s = getSelection();
  if (!s.rangeCount || !s.isCollapsed) return;
  const line = currentLine();
  if (!line) return;
  const kind = kindOf(line);
  const before = textBeforeCaret(line);

  // Block shortcuts, typed at the start of a line.
  if (typed === " ") {
    let m;
    if ((kind === "p" || kind === "bul") && (m = before.match(/^(?:[-*+] )?\[( |x|X)?\] $/))) {
      deleteLeading(line, before.length);
      setKind(line, "task");
      if (m[1] && m[1] !== " ") line.classList.add("done");
      return caretToLineStart(line);
    }
    if (kind !== "p") return;
    if ((m = before.match(/^(#{1,3}) $/))) {
      deleteLeading(line, before.length);
      setKind(line, "h" + m[1].length);
      return caretToLineStart(line);
    }
    if ((m = before.match(/^([-*+]) $/))) {
      deleteLeading(line, before.length);
      setKind(line, "bul");
      if (m[1] !== "-") line.dataset.m = m[1];
      return caretToLineStart(line);
    }
    return;
  }
  if (typed === "-" && kind === "p" && serInline(line) === "---") {
    line.insertAdjacentHTML("afterend", hrLineHTML("---"));
    const hr = line.nextElementSibling;
    line.remove();
    newLineAfter(hr);
    return;
  }

  // Inline marks: **bold**, *italic*, ~~strike~~, ==highlight==, `code`.
  if (!"*_~=`".includes(typed)) return;
  const node = s.anchorNode;
  if (!node || node.nodeType !== 3) return;
  const upto = node.nodeValue.slice(0, s.anchorOffset);
  for (const [re, tag] of INLINE_RULES) {
    const m = upto.match(re);
    if (!m) continue;
    const full = m[0].replace(/^[^*`~=_]/, ""); // drop the guard char of the italic rule
    const inner = m[m.length - 1];
    const start = s.anchorOffset - full.length;
    const r = document.createRange();
    r.setStart(node, start);
    r.setEnd(node, s.anchorOffset);
    r.deleteContents();
    const el = document.createElement(tag);
    el.textContent = inner;
    r.insertNode(el);
    const after = document.createTextNode("​"); // step out of the mark
    el.after(after);
    placeCaret(after, 1);
    return;
  }
}

// ------------------------------------------------------------ slash menu

const SLASH_ITEMS = [
  { k: "p", label: "Text", hint: "Plain text" },
  { k: "h1", label: "Heading 1", hint: "#" },
  { k: "h2", label: "Heading 2", hint: "##" },
  { k: "h3", label: "Heading 3", hint: "###" },
  { k: "bul", label: "Bulleted list", hint: "-" },
  { k: "task", label: "Checklist", hint: "[ ]" },
  { k: "hr", label: "Divider", hint: "---" },
  { k: "source", label: "Markdown source", hint: "Edit raw Markdown" },
];
let slash = null; // { line, items, index }

function updateSlash() {
  const line = currentLine();
  const before = line ? textBeforeCaret(line) : "";
  const m = line && kindOf(line) === "p" && before.match(/^\/([\w ]{0,20})$/);
  if (!m || serInline(line).replace(/​/g, "") !== before) return closeSlash();
  const q = m[1].trim().toLowerCase();
  const items = SLASH_ITEMS.filter((it) => it.label.toLowerCase().includes(q));
  if (!items.length) return closeSlash();
  slash = { line, items, index: slash && slash.line === line ? Math.min(slash.index, items.length - 1) : 0 };
  drawSlash();
}

function drawSlash() {
  const box = $("#slash");
  box.replaceChildren(
    ...slash.items.map((it, i) => {
      const b = document.createElement("button");
      b.className = "si-item" + (i === slash.index ? " on" : "");
      b.innerHTML = `<span>${esc(it.label)}</span><small>${esc(it.hint)}</small>`;
      b.addEventListener("mousedown", (e) => {
        e.preventDefault();
        applySlash(it);
      });
      return b;
    })
  );
  box.hidden = false;
  const s = getSelection();
  const rect = s.rangeCount ? s.getRangeAt(0).getBoundingClientRect() : slash.line.getBoundingClientRect();
  const lr = slash.line.getBoundingClientRect();
  const top = (rect.bottom || lr.bottom) + 4;
  box.style.left = Math.min(Math.max(8, rect.left || lr.left), innerWidth - box.offsetWidth - 8) + "px";
  box.style.top = (top + box.offsetHeight > innerHeight ? Math.max(40, lr.top - box.offsetHeight - 4) : top) + "px";
  box.querySelector(".on")?.scrollIntoView({ block: "nearest" });
}

function closeSlash() {
  slash = null;
  $("#slash").hidden = true;
}

function slashKey(e) {
  if (!slash) return false;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    const n = slash.items.length;
    slash.index = (slash.index + (e.key === "ArrowDown" ? 1 : n - 1)) % n;
    drawSlash();
    return true;
  }
  if (e.key === "Enter" || e.key === "Tab") {
    e.preventDefault();
    applySlash(slash.items[slash.index]);
    return true;
  }
  if (e.key === "Escape") {
    e.preventDefault();
    closeSlash();
    return true;
  }
  return false;
}

function applySlash(item) {
  const line = slash.line;
  closeSlash();
  line.innerHTML = "<br>";
  if (item.k === "hr") {
    line.insertAdjacentHTML("afterend", hrLineHTML("---"));
    const hr = line.nextElementSibling;
    line.remove();
    newLineAfter(hr);
  } else if (item.k === "source") {
    normalize();
    toggleSource(true);
    return;
  } else {
    setKind(line, item.k);
    caretToLineStart(line);
  }
  changed();
}

// ------------------------------------------------------------ format bar

function toggleMark() {
  if (source) return;
  const s = getSelection();
  if (!s.rangeCount) return;
  const r = s.getRangeAt(0);
  const host = (r.startContainer.nodeType === 1 ? r.startContainer : r.startContainer.parentElement).closest("mark");
  // Every highlight the selection touches (or sits inside) is removed;
  // only when there is none is a new one added. This makes the button a toggle.
  const hit = [...ed.querySelectorAll("mark")].filter((m) => r.intersectsNode(m));
  if (host && ed.contains(host) && !hit.includes(host)) hit.push(host);
  if (hit.length) {
    // Unwrap, then select exactly the text that was highlighted so the
    // next press toggles it back on.
    const line = currentLine(hit[0]);
    const off = (node, o) => {
      const pre = document.createRange();
      pre.setStart(line, 0);
      pre.setEnd(node, o);
      return pre.toString().length;
    };
    const a = off(hit[0], 0);
    const last = hit[hit.length - 1];
    const b = off(last, last.childNodes.length);
    hit.forEach((m) => m.replaceWith(...m.childNodes));
    line.normalize(); // merge the text nodes the highlight split
    // Re-select the same characters inside text nodes, so the next press highlights them again.
    const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
    const sel = document.createRange();
    let pos = 0, t, started = false;
    while ((t = walker.nextNode())) {
      const len = t.nodeValue.length;
      if (!started && a <= pos + len) { sel.setStart(t, a - pos); started = true; }
      if (started && b <= pos + len) { sel.setEnd(t, b - pos); break; }
      pos += len;
    }
    if (started) {
      s.removeAllRanges();
      s.addRange(sel);
    }
    return changed();
  } else if (!r.collapsed && currentLine(r.startContainer) === currentLine(r.endContainer)) {
    const m = document.createElement("mark");
    m.appendChild(r.extractContents());
    m.querySelectorAll("mark").forEach((x) => x.replaceWith(...x.childNodes));
    r.insertNode(m);
    const sel = document.createRange();
    sel.selectNodeContents(m);
    s.removeAllRanges();
    s.addRange(sel);
  }
  changed();
}

function toggleKind(kind) {
  if (source) return;
  const lines = selectedLines().filter((l) => !["link", "hr"].includes(kindOf(l)));
  if (!lines.length) return;
  const all = lines.every((l) => kindOf(l) === kind);
  lines.forEach((l) => setKind(l, all ? "p" : kind));
  changed();
}

function toggleSource(force) {
  const next = force === undefined ? !source : force;
  if (next === source) return;
  if (next) {
    src.value = serializeEditor();
    source = true;
    ed.hidden = true;
    src.hidden = false;
    src.focus();
  } else {
    const body = src.value.replace(/\s+$/, "");
    source = false;
    ed.innerHTML = toEditor(body);
    normalize();
    fillPreviews(ed, onPreview);
    src.hidden = true;
    ed.hidden = false;
    ed.focus();
  }
  document.body.classList.toggle("source", source);
  $("#srcBtn").classList.toggle("on", source);
}

$("#fmt").addEventListener("mousedown", (e) => e.preventDefault());
$("#fmt").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (!b) return;
  if (b.id === "srcBtn") return toggleSource();
  if (source) return;
  if (b.dataset.cmd === "mark") toggleMark();
  else if (b.dataset.cmd) {
    document.execCommand(b.dataset.cmd);
    changed();
  } else if (b.dataset.kind) toggleKind(b.dataset.kind);
});

// ------------------------------------------------------------ title bar

// Drag the window from anywhere on the bar except its buttons; double-click rolls it up.
$("#bar").addEventListener("mousedown", (e) => {
  if (e.button !== 0 || e.target.closest("button")) return;
  if (e.detail === 2) {
    toggleCollapse();
    return;
  }
  win.startDragging().catch(() => {});
});

async function toggleCollapse(force) {
  collapsed = force === undefined ? !collapsed : force;
  document.body.classList.toggle("collapsed", collapsed);
  $("#min").innerHTML = collapsed ? ICON.expand : ICON.min;
  $("#min").title = collapsed ? "Expand" : "Minimize to title bar";
  if (collapsed) {
    toggleMenu(false);
    closeSlash();
  }
  await invoke("set_collapsed", { collapsed });
  if (!collapsed) (source ? src : ed).focus();
}
$("#min").addEventListener("click", () => toggleCollapse());

$("#pin").addEventListener("click", async () => {
  if (dirty) await save(false);
  await saving;
  note.pinned = !note.pinned;
  show(false);
  await invoke("set_pinned", { id, pinned: note.pinned });
});

$("#add").addEventListener("click", () => invoke("new_sticky", { color: note ? note.color : "yellow" }));

async function closeSticky() {
  if (dirty) await save(true);
  await saving;
  if (note && !serialize().trim()) {
    await invoke("delete_note", { id, discard: true }); // empty notes aren't kept
    return;
  }
  win.close();
}
$("#close").addEventListener("click", closeSticky);

function toggleMenu(force) {
  const m = $("#menu");
  m.hidden = force === undefined ? !m.hidden : !force;
  document.body.classList.toggle("menu-open", !m.hidden);
  if (!m.hidden) {
    $("#sw").replaceChildren(
      swatches(note.color, (c) => {
        note.color = c;
        show(false);
        toggleMenu(false);
        save(false);
      })
    );
  }
}
$("#more").addEventListener("click", (e) => {
  e.stopPropagation();
  toggleMenu();
});
$("#menu").addEventListener("mousedown", (e) => e.preventDefault());
document.addEventListener("click", (e) => {
  if (!$("#menu").hidden && !$("#menu").contains(e.target) && !e.target.closest("#more")) toggleMenu(false);
});
$("#mList").addEventListener("click", () => {
  toggleMenu(false);
  invoke("show_notes_list");
});
$("#mDel").addEventListener("click", async () => {
  toggleMenu(false);
  if (dirty) await save(false);
  await saving;
  await invoke("delete_note", { id }); // goes to Trash; restore it from the notes list
});

document.addEventListener("keydown", (e) => {
  if (!e.ctrlKey) return;
  const k = e.key.toLowerCase();
  const map = {
    n: () => $("#add").click(),
    w: closeSticky,
    t: () => { if (!source) { document.execCommand("strikeThrough"); changed(); } },
    h: toggleMark,
    l: () => toggleKind("task"),
    m: () => toggleSource(),
    u: () => {},
  };
  if (map[k]) {
    e.preventDefault();
    map[k]();
  }
});

// ------------------------------------------------------------ outside changes

const reload = debounce(async () => {
  if (!id || dirty) return;
  await saving;
  const before = saves;
  let n = await invoke("get_note", { id });
  if (!n) {
    const nid = await invoke("my_note"); // renamed?
    if (nid && nid !== id) {
      id = nid;
      n = await invoke("get_note", { id });
    }
  }
  if (dirty || saves !== before) return; // edited meanwhile: the save merges
  if (!n) return document.activeElement === ed || document.activeElement === src ? undefined : win.close();
  adopt(n);
}, 300);
listen("notes-changed", reload);
window.addEventListener("focus", reload);

load();
