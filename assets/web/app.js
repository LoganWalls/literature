// stacks web UI. No build step: plain DOM against the JSON API in src/web.rs.
// Routes live in the hash: #/ (home), #/?q=... (search), #/read/<key>?s=<section>&hl=<terms>
// (reader; f=<image path> instead of s scrolls to that figure); &item=<key> on any of them opens the detail sheet, and &ref=<id> in the reader opens
// it for the reference list entry with that id.
'use strict';

const $ = (s, root = document) => root.querySelector(s);
// A heading from the outline, with its `$tex$` marked for typesetting like the document's math.
const headingHtml = (s) => esc(s).replace(/\$([^$]+)\$/g, '<span class="math math-inline">$1</span>');
const esc = (s) => String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
// The server wraps matched terms in private-use characters.
const marked = (s) => esc(s).replace(/\uE000/g, '<mark>').replace(/\uE001/g, '</mark>');
const KIND = { web: 'Web page' };
const STATUS = [['to-read', 'To read'], ['reading', 'Reading'], ['read', 'Read']];
const KATEX = 'https://cdn.jsdelivr.net/npm/katex@0.16.11/dist/katex.min';

async function api(path, body) {
  const res = await fetch(path, body === undefined ? {} : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error?.message || `Request failed (${res.status})`);
  return data;
}

// ---------- routing ----------
function route() {
  const [path, qs = ''] = location.hash.replace(/^#\/?/, '').split('?');
  const p = new URLSearchParams(qs);
  const read = path.startsWith('read/') ? decodeURIComponent(path.slice(5)) : null;
  return { read, q: p.get('q') || '', item: p.get('item'), ref: read && p.get('ref'), s: p.get('s'), hl: p.get('hl'), f: read && p.get('f') };
}
function href(r) {
  const p = new URLSearchParams();
  for (const k of ['q', 'item', 'ref', 's', 'hl', 'f']) if (r[k]) p.set(k, r[k]);
  const qs = p.toString();
  return '#/' + (r.read ? 'read/' + encodeURIComponent(r.read) : '') + (qs ? '?' + qs : '');
}
function go(r, replace) {
  if (replace) { history.replaceState(history.state, '', href(r)); render(); } else if (location.hash !== href(r)) location.hash = href(r); else render();
}
const withItem = (key) => href({ ...route(), item: key, ref: null });
const tagHref = (tag) => href({ q: '#' + tag + ' ' });

// ---------- state ----------
const q = $('#q'), main = $('#main');
let home = null;        // last /api/home response (also the tag list for suggestions)
let shown = null;       // what #main shows: 'home', 'q:<query>' or 'read:<key>'
let seq = 0;            // drops responses that arrive after a newer request
let sheetKey = null, sheetSeq = 0, detail = null;
let figs = [], figAt = 0, figKey = null; // the sheet item's figures, the one shown, and whose they are
let aimedAt = null;      // the reader position last scrolled to, so other route changes keep the place
let pushedSheet = false; // the sheet was opened by a navigation we can go back from
let lastList = '';      // the search to return to from the reader

async function loadHome(force) {
  if (!home || force) {
    home = await api('/api/home');
    $('#alltags').innerHTML = home.tags.map((t) => `<option value="${esc(t.tag)}">`).join('');
  }
  return home;
}

async function render() {
  const r = route();
  if (document.activeElement !== q && q.value !== r.q) q.value = r.q;
  $('#clear').hidden = !q.value;
  const want = r.read ? 'read:' + r.read : r.q.trim() ? 'q:' + r.q : 'home';
  if (want !== shown) {
    shown = want;
    const mine = ++seq;
    try {
      if (r.read) await showReader(r, mine);
      else if (r.q.trim()) await showSearch(r.q, mine);
      else await showHome(mine);
    } catch (e) {
      if (mine === seq) main.innerHTML = `<p class="error">${esc(e.message)}</p>`;
    }
  } else if (r.read) aim(r);
  if (!r.read) lastList = r.q;
  tagRow();
  showSheet(r);
}
const refresh = () => { shown = null; return render(); };

// ---------- shared pieces ----------
function fig(c) {
  return c.cover
    ? `<div class="fig"><img src="${esc(c.cover)}" alt="" loading="lazy"></div>`
    : `<div class="fig fig-text"><p>${esc(c.lede || c.title)}</p></div>`;
}
const byline = (c) =>
  (KIND[c.kind] ? `<span class="kind">${KIND[c.kind]}</span>` : '') +
  esc([c.authors, c.year].filter(Boolean).join(', ')) +
  (c.converting ? ' <span class="busy">· converting</span>' : '');
const plate = (c) => `<a class="plate" href="${withItem(c.key)}" aria-current="${sheetKey === c.key}" data-key="${esc(c.key)}">${fig(c)}<h3>${esc(c.title)}</h3><p>${byline(c)}</p></a>`;
const plural = (n, one) => `${n} ${one}${n === 1 ? '' : 's'}`;

// ---------- home ----------
async function showHome(mine) {
  const h = await loadHome(true);
  if (mine !== seq) return;
  document.title = 'Stacks';
  if (!h.total) {
    main.innerHTML = `<p class="none">Your library is empty. Add a paper from a terminal with <code>stacks add &lt;doi | arXiv id | URL | file&gt;</code>.</p>`;
    return;
  }
  const tops = h.collections.filter((c) => !c.depth);
  const kids = (c) => h.collections.filter((k) => k.tag.startsWith(c.tag + '/'));
  const nowClass = h.reading.length === 1 ? 'now few single' : h.reading.length < 3 ? 'now few' : 'now';
  main.innerHTML = `
    <h2 class="sec">Reading <small>${h.reading.length}</small></h2>
    ${h.reading.length ? `<div class="${nowClass}">${h.reading.map(plate).join('')}</div>` : '<p class="none">Nothing in progress. Open a paper and mark it Reading to keep it here.</p>'}
    <h2 class="sec">To read <small>${h.to_read.length}</small></h2>
    ${h.to_read.length ? `<div class="queue">${h.to_read.map(plate).join('')}</div>` : '<p class="none">Your to-read list is empty.</p>'}
    <h2 class="sec">Collections <small>${tops.length}</small></h2>
    ${tops.length ? `<div class="colls">${tops.map((c) => `
      <div class="coll"><a class="coll-open" href="${tagHref(c.tag)}">
        <div class="fan">${c.covers.map((src) => `<div class="fig"><img src="${esc(src)}" alt="" loading="lazy"></div>`).join('')}</div>
        <h3>${esc(c.name)}</h3><span class="n">${plural(c.count, 'item')}</span></a>
        ${kids(c).length ? `<ul>${kids(c).map((k) => `<li><a href="${tagHref(k.tag)}">${esc(k.name)} (${k.count})</a></li>`).join('')}</ul>` : ''}
      </div>`).join('')}</div>` : `<p class="none">No collections yet. Tag items <code>${esc(h.collections_prefix)}/&lt;name&gt;</code> to group them here.</p>`}
    <a class="all" href="${href({ q: '*' })}">Browse all ${plural(h.total, 'item')}</a>`;
}

// ---------- search ----------
const words = (query) => query.split(/\s+/).filter((t) => t && t[0] !== '#' && t !== '*').map((t) => t.replace(/["*]/g, '')).join(' ');

async function showSearch(query, mine) {
  const r = await api('/api/search?q=' + encodeURIComponent(query));
  if (mine !== seq) return;
  document.title = 'Search · Stacks';
  const hl = words(query);
  const hit = (c, p) => {
    // Passages from the text arrive as cleaned HTML (marked below); the index's fallback as text.
    const inner = `<span class="hit-where">${esc(p.where)}</span> ${p.html != null ? `<span class="snip">${p.html}</span>` : marked(p.text)}`;
    return p.section ? `<a class="hit" href="${href({ read: c.key, s: p.section, hl })}">${inner}</a>` : `<span class="hit">${inner}</span>`;
  };
  main.innerHTML = `<div class="results"><p class="count">${plural(r.count, 'result')}</p>${
    r.items.map((c) => `<div class="res">
      <a href="${withItem(c.key)}" tabindex="-1" aria-hidden="true">${fig(c)}</a>
      <div><h3><a href="${withItem(c.key)}">${c.title_marked ? marked(c.title_marked) : esc(c.title)}</a></h3>
      <p class="by">${byline(c)}${c.venue ? ', ' + esc(c.venue) : ''}</p>
      ${(c.passages || []).map((p) => hit(c, p)).join('')}</div></div>`).join('')
    || '<p class="none">Nothing matches. Try fewer words, or remove a #tag.</p>'}</div>`;
  main.querySelectorAll('.snip').forEach((el) => highlight(el, hl));
  typeset(main);
}

// The row under the search box: tag suggestions while typing a #tag, otherwise the tags.
function tagRow() {
  const row = $('#tagrow');
  if (route().read || !home) { row.innerHTML = ''; return; }
  const last = q.value.split(/\s/).pop();
  if (last[0] === '#' && document.activeElement === q) {
    const part = last.slice(1).toLowerCase();
    const match = (t) => t !== part && (t.startsWith(part) || t.includes('/' + part));
    row.innerHTML = home.tags.filter((t) => match(t.tag.toLowerCase())).slice(0, 12)
      .map((t) => `<button class="chip sug" data-sug="${esc(t.tag)}">#${esc(t.tag)} (${t.count})</button>`).join('');
  } else {
    const skip = new RegExp(`^(status|${home.collections_prefix.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')})(/|$)`);
    row.innerHTML = home.tags.filter((t) => !skip.test(t.tag)).map((t) => `<a class="chip" href="${tagHref(t.tag)}">#${esc(t.tag)}</a>`).join('');
  }
}

// ---------- detail sheet ----------
async function showSheet(r) {
  const sheet = $('#sheet'), open = !!(r.item || r.ref);
  const key = r.item || (r.ref && `ref:${r.read}#${r.ref}`);
  document.body.classList.toggle('open', open);
  sheet.inert = !open;
  document.querySelectorAll('.plate').forEach((p) => p.setAttribute('aria-current', p.dataset.key === r.item));
  if (!open) { sheetKey = null; return; }
  if (key === sheetKey) return;
  sheetKey = key;
  const mine = ++sheetSeq;
  $('#detail').innerHTML = '';
  sheet.scrollTop = 0;
  try {
    if (r.ref) {
      detail = null;
      const entry = document.getElementById(r.ref)?.closest('.footnote-definition, li');
      if (!entry) throw new Error('That reference is not in this document.');
      const ref = readRef(entry);
      const found = await api(`/api/lookup?text=${encodeURIComponent(ref.text)}&title=${encodeURIComponent(ref.c?.title || '')}&year=${ref.year || ''}`);
      if (mine !== sheetSeq) return;
      // A reference to something in the library shows its entry, not the reference text.
      if (found.key) go({ ...route(), ref: null, item: found.key }, true);
      else drawRef(ref, found);
      return;
    }
    const d = await api('/api/items/' + encodeURIComponent(r.item));
    if (mine === sheetSeq) drawDetail(d);
  } catch (e) {
    if (mine === sheetSeq) $('#detail').innerHTML = `<div class="d-nofig"></div><p class="error">${esc(e.message)}</p>`;
  }
}

// /files/<key>/<path>, for a file in an item's folder.
const fileUrl = (key, path) => `/files/${encodeURIComponent(key)}/${path.split('/').map(encodeURIComponent).join('/')}`;

function drawDetail(d) {
  detail = d;
  const c = d.csl, venue = c['container-title'];
  const cite = [venue, c.volume && (c.issue ? `${c.volume}(${c.issue})` : c.volume), c.page, d.year].filter(Boolean).join(', ');
  const date = c.issued?.['date-parts']?.[0]?.map((n, i) => (i ? String(n).padStart(2, '0') : n)).join('-');
  // The item's figures, starting at the chosen cover (else the first figure). A redraw of the
  // same item (after an edit) keeps the figure being looked at.
  const first = figKey !== d.key;
  figKey = d.key;
  figs = d.cover && !d.figures.some((f) => f.path === d.cover) ? [{ path: d.cover, extra: true }, ...d.figures] : d.figures;
  if (first || figAt >= figs.length) figAt = Math.max(0, figs.findIndex((f) => f.path === d.cover));
  const many = figs.length > 1;
  const original = d.files.find((f) => f.role === 'primary');
  const row = (k, v) => (v ? `<div><dt>${k}</dt><dd>${v}</dd></div>` : '');
  const link = (url, text) => `<a href="${esc(url)}" target="_blank" rel="noopener">${esc(text)}</a>`;
  const conv = d.conversion.status;
  const wait = { pending: 'Waiting to be converted', running: 'Converting now', failed: 'Conversion failed', none: 'No readable text' }[conv] || 'No readable text';
  const tags = d.tags.filter((t) => !t.startsWith('status/'));
  $('#detail').innerHTML = `
    ${figs.length ? `<figure class="d-fig">
      <a class="fig" id="d-big" target="_blank" rel="noopener" title="Open the image on its own"><img alt=""></a>
      <div class="d-fig-bar">
        ${many ? `<span id="d-fig-n"></span>` : ''}<span id="d-fig-sec"></span><span class="grow"></span>
        <a id="d-fig-go" hidden>Show in paper</a>
        ${many ? `<button type="button" class="d-step" data-fig="-1" aria-label="Previous figure" title="Previous figure (←)">‹</button><button type="button" class="d-step" data-fig="1" aria-label="Next figure" title="Next figure (→)">›</button>` : ''}
      </div>
      ${many ? `<div class="d-thumbs" role="group" aria-label="Figures">${figs.map((f, i) => `<button type="button" class="d-thumb" data-fig-at="${i}" aria-label="Figure ${i + 1} of ${figs.length}"><img src="${esc(fileUrl(d.key, f.path))}" alt="" loading="lazy"></button>`).join('')}</div>` : ''}
      <figcaption id="d-cap"></figcaption>
    </figure>` : '<div class="d-nofig"></div>'}
    <header class="d-head">
      <h2 class="d-title">${esc(d.title)}</h2>
      <p class="d-authors">${esc(d.authors.join(', '))}</p>
      <p class="d-cite">${KIND[d.kind] ? `<span class="kind">${KIND[d.kind]}</span>` : ''}${esc(cite)}</p>
    </header>
    ${d.needs_review ? '<p class="d-note">These details were guessed from the file and may be wrong.</p>' : ''}
    <div class="d-controls">
      <div class="d-status" role="group" aria-label="Reading status">${STATUS.map(([s, l]) => `<button type="button" data-status="${s}" aria-pressed="${d.status === s}">${l}</button>`).join('')}</div>
      <div class="d-actions">
        ${d.content_tokens != null ? `<a class="btn primary" href="${href({ read: d.key })}">Read</a>` : `<span class="d-wait">${wait}</span>`}
        ${original ? `<a class="btn" href="${esc(fileUrl(d.key, original.path))}" target="_blank" rel="noopener">Open ${original.path.endsWith('.pdf') ? 'PDF' : 'saved page'}</a>` : ''}
      </div>
    </div>
    ${c.abstract ? `<section class="d-sec"><h3>Abstract</h3><p>${esc(c.abstract)}</p></section>` : ''}
    <section class="d-sec d-notes"><div class="d-sec-head"><h3>Notes</h3><button type="button" class="d-edit">${d.notes.trim() ? 'Edit' : 'Write a note'}</button></div>
      <div class="d-notes-body">${d.notes.trim() ? d.notes_html : '<p class="d-empty">No notes yet.</p>'}</div></section>
    <section class="d-sec"><h3>Tags</h3><div class="d-taglist">
      ${tags.map((t) => `<span class="tag"><a href="${tagHref(t)}">${esc(t)}</a><button type="button" data-untag="${esc(t)}" aria-label="Remove tag ${esc(t)}">×</button></span>`).join('')}
      <input class="tag-add" placeholder="Add tag" aria-label="Add tag" list="alltags" autocapitalize="off" spellcheck="false"></div></section>
    <section class="d-sec d-pub"><h3>Publication</h3><dl>
      ${row('Published in', esc(venue))}${row('Volume', esc(c.volume))}${row('Issue', esc(c.issue))}${row('Pages', esc(c.page))}
      ${row('Date', esc(date))}${row('Publisher', esc(c.publisher))}${row('Type', esc(c.type))}
      ${row('DOI', c.DOI && link('https://doi.org/' + c.DOI, c.DOI))}${row('arXiv', d.arxiv && link('https://arxiv.org/abs/' + d.arxiv, d.arxiv))}
      ${row('Link', c.URL && (/^https?:\/\//i.test(c.URL) ? link(c.URL, c.URL.replace(/^https?:\/\/(www\.)?/i, '')) : esc(c.URL)))}
      ${row('Citekey', `<code>${esc(d.key)}</code>`)}${row('Added', esc((d.added || '').slice(0, 10)))}
      ${row('Files', d.files.map((f) => link(fileUrl(d.key, f.path), f.path)).join(', '))}
    </dl></section>`;
  if (figs.length) showFig(figAt);
}

// Show figure i (wrapping around) in the sheet's figure area.
function showFig(i) {
  if (!detail || !figs.length || !$('#d-big')) return;
  figAt = (i + figs.length) % figs.length;
  const f = figs[figAt], url = fileUrl(detail.key, f.path);
  $('#d-big').href = url;
  $('#d-big img').src = url;
  if ($('#d-fig-n')) $('#d-fig-n').textContent = `${figAt + 1} / ${figs.length}`;
  $('#d-fig-sec').innerHTML = f.section ? headingHtml(f.section) : '';
  $('#d-cap').innerHTML = f.caption ? headingHtml(f.caption) : '';
  $('#d-cap').hidden = !f.caption;
  // Only figures found in the converted text have a place in the reader.
  const go = $('#d-fig-go');
  go.hidden = f.extra || detail.content_tokens == null;
  go.href = href({ read: detail.key, f: f.path });
  const strip = $('.d-thumbs');
  strip?.querySelectorAll('.d-thumb').forEach((t) => {
    const on = +t.dataset.figAt === figAt;
    t.setAttribute('aria-pressed', on);
    // Bring the thumbnail into the strip's view without scrolling the sheet.
    if (on && t.offsetLeft < strip.scrollLeft) strip.scrollLeft = t.offsetLeft - 8;
    else if (on && t.offsetLeft + t.offsetWidth > strip.scrollLeft + strip.clientWidth) strip.scrollLeft = t.offsetLeft + t.offsetWidth - strip.clientWidth + 8;
  });
  typeset($('#d-fig-sec'));
  typeset($('#d-cap'));
}

// A reference list entry, cleaned of its label and ids, split into parts when it reads as a citation.
function readRef(entry) {
  const copy = entry.cloneNode(true);
  const label = copy.querySelector('.footnote-definition-label')?.textContent.trim();
  copy.querySelectorAll('.footnote-definition-label').forEach((n) => n.remove());
  copy.querySelectorAll('[id]').forEach((n) => n.removeAttribute('id'));
  const text = copy.textContent.replace(/\s+/g, ' ').trim();
  const c = copy.querySelectorAll('p, li, div').length <= 1 && splitCitation(text);
  return { copy, label, text, c, year: text.match(/\b(?:1[89]|20)\d\d(?=[a-z]?\b)/g)?.pop() }; // the last: page numbers come before it
}
const linkify = (html) => html.replace(/https?:\/\/[^\s<]*[^\s<.,)]/g, (u) => `<a href="${u}" target="_blank" rel="noopener noreferrer">${u}</a>`);

// The sheet for a reference that is not in the library: what the reference list says.
function drawRef(ref, ids) {
  const { c } = ref;
  const link = (url, text) => `<a class="btn" href="${esc(url)}" target="_blank" rel="noopener">${text}</a>`;
  const id = ids.arxiv || ids.doi;
  const body = document.createElement('div');
  body.replaceChildren(...ref.copy.childNodes);
  body.querySelectorAll('a[href^="http"]').forEach((a) => { a.target = '_blank'; a.rel = 'noopener noreferrer'; });
  $('#detail').innerHTML = `
    <div class="d-nofig"></div>
    <header class="d-head">
      <h2 class="d-title">${c ? esc(c.title) : ref.label ? `Note ${esc(ref.label)}` : 'Note'}</h2>
      ${c ? `<p class="d-authors">${esc(c.authors)}</p>${c.pub ? `<p class="d-cite">${linkify(esc(c.pub))}</p>` : ''}` : ''}
    </header>
    ${c || id ? `<p class="d-note">Not in your library${id ? `. Add it from a terminal with <code>stacks add ${esc(id)}</code>` : ''}.</p>` : ''}
    ${id ? `<div class="d-controls"><div class="d-actions">
      ${ids.arxiv ? link('https://arxiv.org/abs/' + ids.arxiv, 'Open on arXiv') : ''}${ids.doi ? link('https://doi.org/' + ids.doi, 'Open DOI') : ''}
    </div></div>` : ''}
    <section class="d-sec d-ref">${c || id ? '<h3>Reference</h3>' : ''}${body.innerHTML}</section>`;
}

// A change made in the sheet: post it, redraw the sheet, refresh what is behind it.
async function change(action, body) {
  try {
    drawDetail(await api(`/api/items/${encodeURIComponent(detail.key)}/${action}`, body));
  } catch (e) {
    // Keep what the user typed; say what went wrong at the top of the sheet.
    $('#d-err')?.remove();
    $('#detail').insertAdjacentHTML('afterbegin', `<p class="error" id="d-err" role="alert">${esc(e.message)}</p>`);
    $('#sheet').scrollTop = 0;
    return;
  }
  // The lists behind the sheet and the tag suggestions may have changed.
  await loadHome(true).catch(() => {});
  if (!route().read) refresh();
}

$('#detail').addEventListener('click', (e) => {
  const b = e.target.closest('button');
  if (!b || !detail) return;
  if (b.dataset.figAt) showFig(+b.dataset.figAt);
  else if (b.dataset.fig) showFig(figAt + +b.dataset.fig);
  else if (b.dataset.status) change('status', { status: b.getAttribute('aria-pressed') === 'true' ? null : b.dataset.status });
  else if (b.dataset.untag) change('tags', { remove: [b.dataset.untag] });
  else if (b.classList.contains('d-edit')) {
    b.hidden = true;
    $('.d-notes-body').outerHTML = `<div><textarea class="d-notes-edit" aria-label="Notes (markdown)">${esc(detail.notes)}</textarea>
      <div class="d-notes-btns"><button type="button" class="btn primary d-save">Save note</button><button type="button" class="btn quiet d-cancel">Cancel</button></div></div>`;
    $('.d-notes-edit').focus();
  } else if (b.classList.contains('d-save')) change('notes', { text: $('.d-notes-edit').value });
  else if (b.classList.contains('d-cancel')) drawDetail(detail);
});
$('#detail').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && e.target.classList.contains('tag-add') && e.target.value.trim()) change('tags', { add: [e.target.value.trim()] });
  if (e.key === 's' && (e.metaKey || e.ctrlKey) && e.target.classList.contains('d-notes-edit')) { e.preventDefault(); change('notes', { text: e.target.value }); }
});

function closeSheet() {
  if (!route().item && !route().ref) return;
  if (pushedSheet) { pushedSheet = false; history.back(); } else go({ ...route(), item: null, ref: null }, true);
}
$('#scrim').onclick = closeSheet;
$('.close').onclick = closeSheet;

// ---------- reader ----------
async function showReader(r, mine) {
  main.innerHTML = '';
  let doc;
  try { doc = await api(`/api/items/${encodeURIComponent(r.read)}/content`); } catch (e) {
    if (mine === seq) main.innerHTML = `<div class="readbar"><a class="btn quiet" href="${href({ q: lastList })}">Back</a></div><p class="error">${esc(e.message)}</p>`;
    return;
  }
  if (mine !== seq) return;
  document.title = doc.title + ' · Stacks';
  main.innerHTML = `
    <div class="readbar"><a class="btn quiet" href="${href({ q: lastList })}">Back</a><button type="button" class="btn quiet" id="toc-btn" aria-expanded="false">Contents</button>
      <span class="grow"></span><a class="btn quiet" id="details" href="#">Details</a></div>
    <div class="read-layout">
      <nav class="toc" aria-label="Contents">${doc.outline.map((s) => `<button type="button" class="l${s.level}" data-ord="${s.ord}">${headingHtml(s.heading)}</button>`).join('')}</nav>
      <article class="reader">${doc.html}</article>
    </div>`;
  const art = $('.reader');
  art.querySelectorAll('table').forEach((t) => { const w = document.createElement('div'); w.className = 'table-wrap'; t.replaceWith(w); w.append(t); });
  art.querySelectorAll('a[href^="http"]').forEach((a) => { a.target = '_blank'; a.rel = 'noopener noreferrer'; });
  if (r.hl) highlight(art, r.hl);
  // Coming back to a reader left for a search returns to the place it was left at.
  const y = history.state?.y;
  const place = () => { aim(r, true); if (y != null) scrollTo(0, y); };
  place();
  // Typesetting changes line heights, so find the target again afterwards.
  typeset($('.toc'));
  typeset(art)?.then(() => { if (mine === seq && (r.s || r.f || y != null)) place(); });
  // Images above a requested figure push it down as they load.
  if (r.f) Promise.all([...art.querySelectorAll('img')].map((i) => i.decode().catch(() => {}))).then(() => { if (mine === seq) place(); });
}

// Scroll the reader to the requested section, then to the first match in or after it.
// Only a new reader position scrolls; opening or closing the sheet keeps the place.
function aim(r, force) {
  const art = $('.reader');
  if (!art) return;
  $('#details').href = withItem(r.read);
  const at = [r.read, r.s, r.hl, r.f].join('|');
  if (!force && at === aimedAt) return;
  aimedAt = at;
  const img = r.f && figureIn(art, r.read, r.f);
  if (img) { img.classList.add('aimed'); img.scrollIntoView({ block: 'center' }); return; }
  const head = r.s && document.getElementById('s' + r.s);
  if (!head) { if (!r.item && !r.ref) scrollTo(0, 0); return; }
  const hit = [...art.querySelectorAll('mark')].find((m) => head.compareDocumentPosition(m) & Node.DOCUMENT_POSITION_FOLLOWING);
  (hit || head).scrollIntoView({ block: hit ? 'center' : 'start' });
}

// The reader's <img> for an item-relative image path.
function figureIn(art, key, path) {
  const want = `/files/${key}/${path.replace(/^\.\//, '')}`;
  return [...art.querySelectorAll('img')].find((i) => {
    try { return decodeURIComponent(new URL(i.src).pathname) === want; } catch { return false; }
  });
}

function highlight(root, terms) {
  const alts = terms.split(/\s+/).filter(Boolean).map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  if (!alts.length) return;
  const re = new RegExp(`(?<![\\p{L}\\p{N}])(?:${alts.join('|')})`, 'giu');
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement.closest('.math, script, style') ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  const nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  let left = 400;
  for (const node of nodes) {
    if (left <= 0) break;
    const text = node.nodeValue;
    re.lastIndex = 0;
    let m, at = 0;
    const parts = [];
    while ((m = re.exec(text)) && left > 0) {
      const mk = document.createElement('mark');
      mk.textContent = m[0];
      parts.push(text.slice(at, m.index), mk);
      at = m.index + m[0].length;
      left--;
    }
    if (parts.length) node.replaceWith(...parts, text.slice(at));
  }
}

// Math arrives as TeX in span.math; KaTeX is fetched only for documents that need it.
let katexReady;
function typeset(root) {
  const spans = root.querySelectorAll('.math');
  if (!spans.length) return;
  katexReady ||= new Promise((ok, fail) => {
    document.head.append(Object.assign(document.createElement('link'), { rel: 'stylesheet', href: KATEX + '.css' }));
    document.head.append(Object.assign(document.createElement('script'), { src: KATEX + '.js', onload: ok, onerror: fail }));
  });
  return katexReady.then(() => spans.forEach((el) => {
    const opts = { displayMode: el.classList.contains('math-display'), throwOnError: false, macros: { ...TEX_MACROS } };
    try { window.katex.render(texForKatex(el.textContent), el, opts); } catch { /* leave the TeX */ }
  })).catch(() => { katexReady = null; });
}

main.addEventListener('click', (e) => {
  const ord = e.target.closest('.toc button')?.dataset.ord;
  if (ord) {
    document.getElementById('s' + ord)?.scrollIntoView({ block: 'start' });
    $('.toc').classList.remove('show');
    $('#toc-btn').setAttribute('aria-expanded', 'false');
  } else if (e.target.closest('#toc-btn')) {
    const open = $('.toc').classList.toggle('show');
    $('#toc-btn').setAttribute('aria-expanded', open);
  }
  // In-document links must not replace the route in the hash. A link to a reference list entry
  // (or footnote) opens it in the sheet; any other in-document link scrolls to its target.
  const a = refLink(e);
  if (a) {
    e.preventDefault();
    hideCite();
    const id = decodeURIComponent(a.getAttribute('href').slice(1));
    if (!refEntry(a)) { document.getElementById(id)?.scrollIntoView({ block: 'center' }); return; }
    const r = route();
    // Replace an open sheet rather than stacking one history entry per reference.
    if (!r.item && !r.ref) pushedSheet = true;
    go({ ...r, item: null, ref: id }, !!(r.item || r.ref));
  }
});

// ---------- reference popover ----------
// Hovering or focusing a reference link shows the entry it points to.
const canHover = matchMedia('(hover: hover)');
const cite = Object.assign(document.createElement('div'), { id: 'cite', hidden: true });
cite.setAttribute('role', 'tooltip');
document.body.append(cite);
let citeFor = null, citeTimer;
const refLink = (e) => e.target.closest?.('.reader a[href^="#"]');
// The reference list entry or footnote a link points to, if it points to one.
const refEntry = (a) => document.getElementById(decodeURIComponent(a.getAttribute('href').slice(1)))?.closest('.footnote-definition, li');
function showCite(a) {
  clearTimeout(citeTimer);
  if (citeFor === a) return true;
  const entry = refEntry(a);
  if (!entry) return false;
  const { c, copy } = readRef(entry);
  if (c) {
    const pub = linkify(esc(c.pub));
    cite.innerHTML = `<p class="c-title">${esc(c.title)}</p><p>${esc(c.authors)}</p>${pub ? `<p class="c-pub">${pub}</p>` : ''}`;
  } else cite.replaceChildren(...copy.childNodes);
  cite.hidden = false;
  citeFor = a;
  const r = a.getBoundingClientRect(), w = cite.offsetWidth, h = cite.offsetHeight;
  const above = r.bottom + 8 + h > innerHeight - 8 && r.top - 8 - h > 0;
  cite.style.left = Math.max(12, Math.min(r.left + r.width / 2 - w / 2, innerWidth - w - 12)) + 'px';
  cite.style.top = (above ? r.top - 8 - h : r.bottom + 8) + 'px';
  return true;
}
// Split a reference written as "Authors. Title. Publication." into its parts; null when
// the text does not look like one (an ordinary footnote, say), so it is shown as written.
function splitCitation(text) {
  text = text.replace(/\s+/g, ' ').trim();
  if (!/\b(1[89]|20)\d\d[a-z]?\b/.test(text)) return null;
  const stop = /[.?!](?=\s)/g;
  let m, authors;
  while ((m = stop.exec(text))) {
    const word = text.slice(0, m.index).split(' ').pop();
    if (/^\p{Lu}$|^(\p{Lu}[.-]+)+\p{Lu}$/u.test(word)) continue; // an initial, not the end of the names
    authors = text.slice(0, m.index);
    break;
  }
  if (!authors || m[0] !== '.') return null;
  const names = authors.split(/[\s,]+/).filter(Boolean);
  const named = names.filter((w) => /^\p{Lu}/u.test(w) || /^(and|et|al|of|the|for|de|del|der|van|von|la|le|di|da|dos|bin|&)$/.test(w)).length;
  if (names.length > 2 && named / names.length < 0.8) return null;
  let rest = text.slice(m.index + 1).trim(), title = rest, pub = '';
  const end = /[.?!](?=\s)/.exec(rest);
  if (end) {
    title = rest.slice(0, end.index + (end[0] === '.' ? 0 : 1));
    pub = rest.slice(end.index + 1).trim();
  } else {
    const tail = rest.match(/^(.*),\s*((?:\p{L}+ )?\d{4}[a-z]?)\.?$/u);
    if (tail) [, title, pub] = tail;
  }
  title = title.replace(/\.$/, '');
  return title ? { authors, title, pub: pub.replace(/\.$/, '') } : null;
}
function hideCite(delay = 0) {
  clearTimeout(citeTimer);
  citeTimer = setTimeout(() => { cite.hidden = true; citeFor = null; }, delay);
}
main.addEventListener('mouseover', (e) => { const a = canHover.matches && refLink(e); if (a) showCite(a); });
main.addEventListener('mouseout', (e) => { if (refLink(e)) hideCite(150); });
main.addEventListener('focusin', (e) => { const a = refLink(e); if (a && a.matches(':focus-visible')) showCite(a); });
main.addEventListener('focusout', (e) => { if (refLink(e)) hideCite(150); });
cite.addEventListener('mouseenter', () => clearTimeout(citeTimer));
cite.addEventListener('mouseleave', () => hideCite(150));
addEventListener('scroll', () => { if (citeFor) hideCite(); }, { passive: true });
addEventListener('hashchange', () => hideCite());
addEventListener('keydown', (e) => { if (e.key === 'Escape' && citeFor) hideCite(); });
document.addEventListener('click', (e) => { if (citeFor && !e.target.closest('#cite') && !refLink(e)) hideCite(); });

// ---------- events ----------
let typing;
q.addEventListener('input', () => {
  $('#clear').hidden = !q.value;
  tagRow();
  clearTimeout(typing);
  typing = setTimeout(() => {
    if (!q.value.trim()) { if (!leaveSearch() && !route().read) go({ q: q.value }, true); return; }
    if (!route().read) return go({ q: q.value }, true);
    // A search from the reader is a new history entry that remembers the reading position.
    history.replaceState({ ...history.state, y: scrollY }, '');
    go({ q: q.value });
    history.replaceState({ fromReader: true }, '');
  }, 120);
});
q.addEventListener('focus', tagRow);
q.addEventListener('blur', () => setTimeout(tagRow, 150));
$('#clear').onclick = () => { q.value = ''; if (!leaveSearch()) { go({}); q.focus(); } };
// Leaving a search started from the reader goes back to the reader; false for any other search.
function leaveSearch() {
  if (!history.state?.fromReader || route().read) return false;
  clearTimeout(typing);
  q.blur();
  history.back();
  return true;
}
$('#tagrow').addEventListener('click', (e) => {
  const sug = e.target.closest('[data-sug]')?.dataset.sug;
  if (!sug) return;
  q.value = q.value.replace(/\S*$/, '#' + sug + ' ');
  q.focus();
  go({ q: q.value }, true);
});
document.addEventListener('click', (e) => {
  const a = e.target.closest('a[href^="#/"]');
  if (!a) return;
  const next = new URLSearchParams(a.getAttribute('href').split('?')[1] || '').get('item');
  pushedSheet = !!next && !route().item;
  if (a.matches('.chip, .tag a, .coll a')) { q.value = ''; scrollTo(0, 0); }
});
document.addEventListener('keydown', (e) => {
  const field = /INPUT|TEXTAREA/.test(document.activeElement.tagName);
  if (e.key === 'Escape') {
    if (document.activeElement === q && leaveSearch()) return;
    if (field) document.activeElement.blur(); else closeSheet();
  }
  if (e.key === '/' && !field) { e.preventDefault(); q.focus(); q.select(); }
  // Arrow keys step through the open item's figures.
  if ((e.key === 'ArrowLeft' || e.key === 'ArrowRight') && !field && !e.altKey && !e.metaKey && !e.ctrlKey
    && route().item && detail && figs.length > 1) {
    e.preventDefault();
    showFig(figAt + (e.key === 'ArrowLeft' ? -1 : 1));
  }
});
addEventListener('hashchange', render);
loadHome().catch(() => {}).finally(render);
