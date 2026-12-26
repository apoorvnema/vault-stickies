// Shared helpers for the notes board and sticky windows.
const T = window.__TAURI__;
const invoke = T.core.invoke;
const listen = T.event.listen;
const $ = (s, el = document) => el.querySelector(s);

// No browser right-click menu anywhere (Back, Reload, Inspect, Cut/Copy/Paste…).
// Keyboard shortcuts (Ctrl+C/X/V) still work in text.
document.addEventListener("contextmenu", (e) => e.preventDefault());
// Also block the browser's own shortcuts for reload and print.
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  if (e.key === "F5" || (e.ctrlKey && (k === "r" || k === "p" || (e.shiftKey && k === "r")))) e.preventDefault();
});

const IS_WINDOWS = navigator.userAgent.includes("Windows");
const SYSTEM_TRASH = IS_WINDOWS ? "Windows Recycle Bin" : navigator.userAgent.includes("Mac OS") ? "Mac's Trash" : "system trash";

// Styles that only Linux needs hang off this class.
if (navigator.userAgent.includes("Linux")) document.documentElement.classList.add("linux");

const COLORS = ["yellow", "green", "pink", "purple", "blue", "gray", "charcoal"];

const ICON = {
  plus: '<svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>',
  x: '<svg viewBox="0 0 24 24"><path d="M18 6 6 18M6 6l12 12"/></svg>',
  more: '<svg viewBox="0 0 24 24"><circle cx="5" cy="12" r="1.2"/><circle cx="12" cy="12" r="1.2"/><circle cx="19" cy="12" r="1.2"/></svg>',
  trash: '<svg viewBox="0 0 24 24"><path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6"/></svg>',
  palette: '<svg viewBox="0 0 24 24"><path d="M12 22a10 10 0 1 1 10-10c0 2.8-2.2 4-4 4h-2a2 2 0 0 0-1.5 3.3A1.7 1.7 0 0 1 12 22z"/><circle cx="7.5" cy="10.5" r="1"/><circle cx="12" cy="7.5" r="1"/><circle cx="16.5" cy="10.5" r="1"/></svg>',
  pop: '<svg viewBox="0 0 24 24"><path d="M14 3h7v7M10 14 21 3M21 14v5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5"/></svg>',
  list: '<svg viewBox="0 0 24 24"><path d="M8 6h13M8 12h13M8 18h13M3.5 6h.01M3.5 12h.01M3.5 18h.01"/></svg>',
  check: '<svg viewBox="0 0 24 24"><rect x="3" y="3" width="18" height="18" rx="3"/><path d="m8 12 3 3 5-6"/></svg>',
  search: '<svg viewBox="0 0 24 24"><circle cx="11" cy="11" r="7"/><path d="m21 21-4.3-4.3"/></svg>',
  pin: '<svg viewBox="0 0 24 24"><path d="M12 17v5M9 10.8a2 2 0 0 1-1.1 1.8l-1.8.9A2 2 0 0 0 5 15.2V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.8a2 2 0 0 0-1.1-1.8l-1.8-.9a2 2 0 0 1-1.1-1.8V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/></svg>',
  restore: '<svg viewBox="0 0 24 24"><path d="M3 12a9 9 0 1 0 3-6.7L3 8M3 3v5h5"/></svg>',
  code: '<svg viewBox="0 0 24 24"><path d="M4 9h16M4 15h16M10 3 8 21M16 3l-2 18"/></svg>',
  min: '<svg viewBox="0 0 24 24"><path d="M5 12h14"/></svg>',
  expand: '<svg viewBox="0 0 24 24"><path d="m6 9 6 6 6-6"/></svg>',
  sync: '<svg viewBox="0 0 24 24"><path d="M21 12a9 9 0 0 1-15.5 6.2L3 16M3 12a9 9 0 0 1 15.5-6.2L21 8M21 3v5h-5M3 21v-5h5"/></svg>',
  settings: '<svg viewBox="0 0 24 24"><path d="M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6"/></svg>',
};

function esc(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function inline(s) {
  return esc(s)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+?)\*\*/g, "<b>$1</b>")
    .replace(/__([^_]+?)__/g, "<b>$1</b>")
    .replace(/~~([^~]+?)~~/g, "<s>$1</s>")
    .replace(/==([^=]+?)==/g, "<mark>$1</mark>")
    .replace(/(^|[^*\w/])\*([^*\s](?:[^*]*?[^*\s])?)\*(?![*\w])/g, "$1<i>$2</i>")
    .replace(/\[\[([^\]|]+)\|([^\]]+)\]\]/g, '<span class="wl">$2</span>')
    .replace(/\[\[([^\]]+)\]\]/g, '<span class="wl">$1</span>')
    .replace(/\[([^\]]+)\]\((https?:[^)\s]+)\)/g, '<a href="$2">$1</a>')
    .replace(/(^|[\s(])(https?:\/\/[^\s<)]+)/g, '$1<a href="$2">$2</a>');
}

// ---- link preview cards: a line that is only a link renders as a card
const LINK_LINE = /^\s*(?:\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)|<?(https?:\/\/[^\s>]+)>?)\s*$/;

function linkOnly(line) {
  const m = line.match(LINK_LINE);
  return m ? { title: m[1] || "", url: m[2] || m[3] } : null;
}

function hostOf(url) {
  try {
    return new URL(url).hostname.replace(/^www\./, "");
  } catch {
    return url;
  }
}

function linkCardHTML(url, title) {
  return `<span class="lcard" data-url="${esc(url)}">
      <span class="lc-img"></span>
      <span class="lc-txt"><span class="lc-title">${esc(title || hostOf(url))}</span>
      <span class="lc-desc"></span><span class="lc-site">${esc(hostOf(url))}</span></span>
    </span>`;
}

/** Fills link cards under `root` with title, description and image. */
async function fillPreviews(root, onTitle) {
  for (const card of root.querySelectorAll(".lcard:not(.filled)")) {
    card.classList.add("filled");
    const url = card.dataset.url;
    try {
      const p = await invoke("link_preview", { url });
      if (p.title) card.querySelector(".lc-title").textContent = p.title;
      card.querySelector(".lc-desc").textContent = p.description || "";
      card.querySelector(".lc-site").textContent = p.site || hostOf(url);
      if (p.image) {
        const img = new Image();
        img.onload = () => card.querySelector(".lc-img").replaceChildren(img);
        img.referrerPolicy = "no-referrer";
        img.src = p.image;
      } else card.classList.add("noimg");
      if (onTitle) onTitle(card, p);
    } catch {
      card.classList.add("noimg", "failed");
    }
  }
}

/**
 * The order to show `n` lines in: within each run of checklist items, ticked
 * ones go after those still to do, like Google Keep. An item keeps the lines
 * nested under it. `info(i)` gives { ind, done } for a checklist item, { ind }
 * for a bullet, and null for anything else. Returns line numbers.
 */
function doneLast(n, info) {
  const sort = (from, to) => {
    const out = [];
    let i = from;
    while (i < to) {
      const first = info(i);
      if (!first || first.done === undefined) {
        out.push(i++);
        continue;
      }
      const todo = [];
      const done = [];
      while (i < to) {
        const it = info(i);
        if (!it || it.done === undefined || it.ind !== first.ind) break;
        const start = i++;
        while (i < to && info(i) && info(i).ind > first.ind) i++;
        (it.done ? done : todo).push(start, ...sort(start + 1, i));
      }
      out.push(...todo, ...done);
    }
    return out;
  };
  return sort(0, n);
}

/** doneLast for the lines of a note body. */
function doneLastLines(lines) {
  return doneLast(lines.length, (i) => {
    const m = lines[i].match(/^(\s*)[-*+] (?:\[( |x|X)\])?/);
    if (!m) return null;
    return m[2] === undefined ? { ind: m[1].length } : { ind: m[1].length, done: m[2] !== " " };
  });
}

/** Small, safe Markdown renderer: headings, lists, checklists, rules, inline marks. */
function render(body) {
  const lines = body.split("\n");
  let html = "";
  let list = null;
  const closeList = () => {
    if (list) html += `</${list}>`;
    list = null;
  };
  const openList = (t, cls = "") => {
    if (list !== t) {
      closeList();
      html += `<${t}${cls ? ` class="${cls}"` : ""}>`;
      list = t;
    }
  };
  // Ticked items show last; data-line still names the line in the file.
  doneLastLines(lines).forEach((i) => {
    const ln = lines[i];
    let m;
    if ((m = ln.match(/^(\s*)[-*+] \[( |x|X)\] ?(.*)$/))) {
      openList("ul");
      const done = m[2] !== " ";
      html += `<li class="task${done ? " done" : ""}" data-line="${i}" style="margin-left:${m[1].length * 6}px"><span class="cb"></span><span class="tx">${inline(m[3])}</span></li>`;
      return;
    }
    if ((m = ln.match(/^(\s*)[-*+] (.*)$/))) {
      openList("ul");
      html += `<li class="bul" style="margin-left:${m[1].length * 6}px">${inline(m[2])}</li>`;
      return;
    }
    if ((m = ln.match(/^(\s*)\d+[.)] (.*)$/))) {
      openList("ol");
      html += `<li>${inline(m[2])}</li>`;
      return;
    }
    closeList();
    const link = linkOnly(ln);
    if (link) {
      html += `<div class="lwrap">${linkCardHTML(link.url, link.title)}</div>`;
    } else if ((m = ln.match(/^(#{1,6}) (.*)$/))) {
      const l = Math.min(m[1].length, 3);
      html += `<h${l}>${inline(m[2])}</h${l}>`;
    } else if (/^\s*(---|\*\*\*|___)\s*$/.test(ln)) {
      html += "<hr>";
    } else if (!ln.trim()) {
      html += '<div class="gap"></div>';
    } else {
      html += `<p>${inline(ln)}</p>`;
    }
  });
  closeList();
  return html;
}

function toggleTask(body, line) {
  const lines = body.split("\n");
  const l = lines[line];
  if (l === undefined) return body;
  lines[line] = /\[ \]/.test(l) ? l.replace("[ ]", "[x]") : l.replace(/\[[xX]\]/, "[ ]");
  return lines.join("\n");
}

function openLink(e) {
  const a = e.target.closest("a[href]");
  if (!a) return false;
  e.preventDefault();
  e.stopPropagation();
  T.opener.openUrl(a.getAttribute("href")).catch(() => {});
  return true;
}

function debounce(fn, ms) {
  let t;
  return (...a) => {
    clearTimeout(t);
    t = setTimeout(() => fn(...a), ms);
  };
}

function swatches(current, onPick) {
  const wrap = document.createElement("div");
  wrap.className = "swatches";
  for (const c of COLORS) {
    const b = document.createElement("button");
    b.className = "swatch" + (c === current ? " on" : "");
    b.dataset.c = c;
    b.title = c[0].toUpperCase() + c.slice(1);
    b.addEventListener("mousedown", (e) => e.preventDefault());
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      onPick(c);
    });
    wrap.appendChild(b);
  }
  return wrap;
}
