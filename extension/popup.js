// The popup: opening it saves the tab (the background worker does the work), then shows the
// saved item with its reading status and tags, and the papers still waiting for a PDF.

import { api, serverAddress, serverUrl, DEFAULT_SERVER } from './api.js';

const STATUSES = [['to-read', 'To read'], ['reading', 'Reading'], ['read', 'Read']];
const $ = (sel) => document.querySelector(sel);
const main = $('#main');

/** h('p', { class: 'x' }, 'text', node, ...) — text is never parsed as HTML. */
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (v !== null && v !== undefined && v !== false) el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}

let tab = null;      // the tab the popup was opened on
let base = DEFAULT_SERVER;
let saved = null;    // { result, item, pdf } from the background worker
let item = null;     // the item's current details

const itemRoute = (action = '') => `/api/items/${encodeURIComponent(item.key)}${action}`;
const byline = (parts) => parts.filter(Boolean).join(' · ');

function showBusy(text) {
  main.replaceChildren(h('p', { class: 'state busy' }, text));
}

function showError(error) {
  const offline = error.kind === 'offline';
  main.replaceChildren(
    h('p', { class: 'state bad' }, offline ? 'Stacks is not running' : 'Not saved'),
    offline
      ? h('p', { class: 'message' }, 'Nothing answered at ', h('code', {}, base), '. Start it with ', h('code', {}, 'stacks serve'), ', then try again.')
      : h('p', { class: 'message' }, error.message),
  );
  if (error.kind !== 'unsupported') main.append(h('button', { class: 'plain', onclick: save }, 'Try again'));
}

/** What happened, in the line above the title. */
function stateLine() {
  const { status } = saved.result;
  if (saved.pdf === 'fetched') return status === 'added' ? 'Added with its PDF' : 'PDF added to this paper';
  if (status === 'added') return 'Added to your library';
  if (status === 'merged') return 'PDF added to this paper';
  return 'Already in your library';
}

function notices() {
  const out = [];
  if (item.waiting) {
    const why = saved.pdf === 'none'
      ? 'No PDF link was found on this page.'
      : saved.pdf === 'failed'
        ? 'The PDF could not be downloaded from this page.'
        : 'Stacks has no PDF for this paper yet.';
    out.push(h('p', { class: 'notice warn' }, h('strong', {}, 'Waiting for PDF'), `${why} Open the PDF in a tab and click the button again.`));
  } else if (item.conversion.status === 'failed') {
    out.push(h('p', { class: 'notice warn' }, h('strong', {}, 'The full text could not be converted'), 'Run ', h('code', {}, `stacks reconvert ${item.key}`), ' to try again.'));
  } else if (item.content_tokens == null && ['pending', 'running'].includes(item.conversion.status)) {
    out.push(h('p', { class: 'notice' }, 'Converting the full text. It will be searchable when that finishes.'));
  }
  if (item.needs_review) {
    out.push(h('p', { class: 'notice warn' }, h('strong', {}, 'Check the details'), 'No DOI or arXiv number was found, so the title, authors and year are a guess.'));
  }
  return out;
}

function showItem() {
  const tags = item.tags.filter((t) => !t.startsWith('status/'));
  const justAdded = saved.result.status === 'added';
  main.replaceChildren(
    h('p', { class: 'state' }, stateLine()),
    h('h1', { class: 'title' }, item.title),
    h('p', { class: 'byline' }, byline([item.authors_short, item.year, item.csl['container-title']])),
    ...notices(),
    h('div', { class: 'row' },
      h('span', { class: 'label' }, 'Status'),
      h('div', { class: 'seg', role: 'group', 'aria-label': 'Reading status' },
        ...STATUSES.map(([value, label]) => h('button', {
          'aria-pressed': String(item.status === value),
          onclick: () => change('/status', { status: item.status === value ? null : value }),
        }, label)))),
    h('div', { class: 'row' },
      h('span', { class: 'label' }, 'Tags'),
      h('div', { class: 'tags' },
        ...tags.map((t) => h('span', { class: 'tag' }, t,
          h('button', { 'aria-label': `Remove tag ${t}`, onclick: () => change('/tags', { remove: [t] }) }, '×'))),
        h('input', { id: 'newtag', list: 'alltags', placeholder: 'Add a tag', 'aria-label': 'Add a tag', spellcheck: 'false', onkeydown: addTag }))),
    h('div', { class: 'actions' },
      h('a', { href: `${base}/#/?item=${encodeURIComponent(item.key)}`, target: '_blank', rel: 'noopener' }, 'Open in Stacks'),
      h('span', { class: 'spacer' }),
      justAdded ? h('button', { class: 'plain', onclick: remove }, 'Remove') : null),
  );
}

function addTag(e) {
  const tag = e.target.value.trim().replace(/^#/, '');
  if (e.key !== 'Enter' || !tag) return;
  change('/tags', { add: [tag] }).then(() => $('#newtag')?.focus());
}

/** A change to the item; the server replies with its new details. */
async function change(action, body) {
  try {
    item = await api(itemRoute(action), body);
    showItem();
  } catch (e) {
    main.append(h('p', { class: 'notice warn' }, e.message));
  }
}

async function remove() {
  try {
    await api(itemRoute('/remove'), {});
    chrome.runtime.sendMessage({ type: 'forget', tabId: tab.id }).catch(() => {});
    main.replaceChildren(
      h('p', { class: 'state busy' }, 'Removed'),
      h('p', { class: 'message' }, `“${item.title}” was moved to the library's trash.`),
    );
    showWaiting();
  } catch (e) {
    main.append(h('p', { class: 'notice warn' }, e.message));
  }
}

async function showWaiting() {
  let list;
  try {
    list = await api('/api/waiting');
  } catch {
    return;
  }
  $('#waiting').hidden = list.count === 0;
  $('#waiting-count').textContent = list.count ? `(${list.count})` : '';
  $('#waiting-list').replaceChildren(...list.items.map((p) => h('li', {},
    /^https?:\/\//i.test(p.url || '') ? h('a', { href: p.url, target: '_blank', rel: 'noopener noreferrer' }, p.title) : h('span', { class: 'name' }, p.title),
    h('p', { class: 'byline' }, byline([p.authors, p.year])))));
}

async function showTagSuggestions() {
  try {
    const { tags } = await api('/api/home');
    $('#alltags').replaceChildren(...tags.filter((t) => !t.tag.startsWith('status/')).map((t) => h('option', { value: t.tag })));
  } catch { /* suggestions are optional */ }
}

async function save() {
  showBusy('Saving…');
  const reply = await chrome.runtime.sendMessage({ type: 'capture', tab: { id: tab.id, url: tab.url } });
  if (reply.error) {
    showError(reply.error);
    showWaiting();
    return;
  }
  saved = reply.saved;
  item = saved.item;
  try {
    // The worker may answer from memory: show the item as it is now.
    item = await api(itemRoute());
  } catch (e) {
    if (e.status === 404) {
      // Removed since: forget it and save afresh.
      await chrome.runtime.sendMessage({ type: 'forget', tabId: tab.id });
      return save();
    }
  }
  showItem();
  showWaiting();
  showTagSuggestions();
}

chrome.runtime.onMessage.addListener((msg) => {
  if (msg.type === 'progress' && tab && msg.tabId === tab.id && !saved) showBusy(msg.stage);
});

$('#server').addEventListener('change', async (e) => {
  const value = serverAddress(e.target.value.trim());
  $('#server-error').hidden = value !== null;
  if (value === null) return; // not an http(s) address: keep the old one
  await chrome.storage.local.set({ server: value === DEFAULT_SERVER ? '' : value });
  base = await serverUrl();
  e.target.value = base;
  $('#library').href = base;
});

(async () => {
  base = await serverUrl();
  $('#library').href = base;
  $('#server').value = base;
  [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  await save();
})();
