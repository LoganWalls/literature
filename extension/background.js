// The work behind the button. It runs here, not in the popup, so a save finishes even if the
// popup is closed straight after the click.

import { api, base64 } from './api.js';

const TAGS = ['status/to-read'];
const MAX_PDF_TRIES = 5;
const MAX_PDF_BYTES = 150 * 1024 * 1024;
const PDF_TIMEOUT_MS = 120_000;

/** tabId -> { url, promise }: the save running for a tab, or its result once finished. */
const jobs = new Map();

/**
 * Runs inside the page: its address, whether it is a PDF, links that may be its PDF (best
 * first), and the page as rendered. Must not use anything from outside this function.
 */
function readPage() {
  const meta = (name) => {
    for (const m of document.querySelectorAll('meta[name], meta[property]')) {
      const key = (m.getAttribute('name') || m.getAttribute('property') || '').toLowerCase();
      if (key === name && m.content) return m.content.trim();
    }
    return null;
  };
  const pdfs = [];
  const add = (link) => {
    if (!link) return;
    try {
      const u = new URL(link, document.baseURI);
      if (/^https?:$/.test(u.protocol) && !pdfs.includes(u.href)) pdfs.push(u.href);
    } catch { /* not a link */ }
  };
  // What the publisher declares to be the PDF.
  add(meta('citation_pdf_url'));
  add(meta('bepress_citation_pdf_url'));
  for (const l of document.querySelectorAll('link[rel~="alternate"][type="application/pdf"]')) add(l.getAttribute('href'));
  // Then links that both point at a PDF and say so.
  for (const a of document.querySelectorAll('a[href]')) {
    if (pdfs.length >= 4) break;
    const href = a.getAttribute('href').toLowerCase();
    const label = `${a.textContent} ${a.getAttribute('aria-label') || ''} ${a.title || ''}`.toLowerCase();
    const toPdf = /\.pdf($|[?#])/.test(href) || /\/(e?pdf|pdfdirect|pdfft)([/?]|$)/.test(href);
    if (toPdf && /\bpdf\b|download/.test(label) && !/suppl|appendix/.test(label + href)) add(a.getAttribute('href'));
  }
  return {
    url: location.href,
    isPdf: document.contentType === 'application/pdf' || !!document.querySelector('body > embed[type="application/pdf"]'),
    pdfs,
    html: '<!DOCTYPE html>\n' + document.documentElement.outerHTML,
  };
}

/**
 * Some "PDF" links open a viewer page. These rewrites are the addresses that serve the file
 * itself on Wiley (`pdfdirect`) and on Atypon-hosted journals (`?download=true`).
 * UNTESTED: written from memory of those sites, not checked against them.
 */
function variants(url) {
  const out = [url];
  const viewer = /\/doi\/(e?pdf|pdfplus|reader)\//;
  if (viewer.test(url)) {
    out.push(url.replace(viewer, '/doi/pdfdirect/'));
    const direct = new URL(url.replace(viewer, '/doi/pdf/'));
    direct.searchParams.set('download', 'true');
    out.push(direct.href);
  }
  return out;
}

/** Whether `host` is this computer or a device on the local network (best effort, by name). */
function isLocalHost(host) {
  const h = host.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  if (h.includes(':')) { // IPv6: loopback, unspecified, private, link-local, IPv4-mapped
    return h === '::1' || h === '::' || /^f[cd]/.test(h) || /^fe[89ab]/.test(h) || h.startsWith('::ffff:');
  }
  const ip = h.match(/^(\d+)\.(\d+)\.\d+\.\d+$/);
  if (ip) {
    const [a, b] = [Number(ip[1]), Number(ip[2])];
    return a === 0 || a === 10 || a === 127 || (a === 169 && b === 254) || (a === 172 && b >= 16 && b <= 31)
      || (a === 192 && b === 168) || (a === 100 && b >= 64 && b <= 127) || a >= 224;
  }
  return !h.includes('.') || /\.(localhost|local|internal|lan|home|home\.arpa)$/.test(h);
}

/**
 * Whether a link found on the page at `pageUrl` may be downloaded. The page chooses its links,
 * so they must not reach this computer or the local network, unless the page itself is served
 * from that same place (same host and port).
 */
function mayFetch(url, pageUrl) {
  try {
    const u = new URL(url);
    return /^https?:$/.test(u.protocol) && (!isLocalHost(u.hostname) || u.origin === new URL(pageUrl).origin);
  } catch {
    return false;
  }
}

/**
 * Download `url` as the user (their cookies and logins); null unless it really is a PDF.
 * `pageUrl` is the page the link came from: see `mayFetch`. The download stops early when
 * the response is not a PDF or is too large, and after PDF_TIMEOUT_MS.
 */
async function fetchPdf(url, pageUrl) {
  if (!mayFetch(url, pageUrl)) return null;
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), PDF_TIMEOUT_MS);
  try {
    const res = await fetch(url, { credentials: 'include', signal: abort.signal, headers: { Accept: 'application/pdf,*/*;q=0.8' } });
    // The link may have been redirected: apply the same rule to where it ended up.
    if (!res.ok || !res.body || !mayFetch(res.url, pageUrl)) return null;
    if (Number(res.headers.get('Content-Length')) > MAX_PDF_BYTES) return null;
    const reader = res.body.getReader();
    const chunks = [];
    let size = 0;
    let checked = false;
    for (;;) {
      const { done, value } = await reader.read();
      if (value) {
        chunks.push(value);
        size += value.length;
      }
      if (size > MAX_PDF_BYTES) return null;
      if (!checked && (size >= 1024 || done)) {
        const head = new TextDecoder('latin1').decode(await new Blob(chunks).slice(0, 1024).arrayBuffer());
        if (!head.includes('%PDF-')) return null;
        checked = true;
      }
      if (done) break;
    }
    return await new Blob(chunks).arrayBuffer();
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
    abort.abort(); // stops a download that was given up on
  }
}

function fail(message, kind) {
  return Object.assign(new Error(message), { kind });
}

/**
 * Save what `tab` shows. Resolves to the server's `{ result, item }`, plus `pdf`:
 * 'fetched' | 'failed' | 'none' when the paper needed its PDF fetched by the browser.
 */
async function capture(tab, report) {
  if (!/^https?:\/\//.test(tab.url || '')) {
    throw fail('This page cannot be saved. Stacks saves web pages and PDFs opened from the web.', 'unsupported');
  }
  report('Reading the page…');
  let page = null;
  try {
    const [frame] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: readPage });
    page = frame?.result || null;
  } catch { /* Chrome's PDF viewer and a few protected pages refuse scripts */ }

  if (!page || page.isPdf) {
    report('Sending the PDF…');
    const pdf = await fetchPdf(tab.url, tab.url);
    if (!pdf) {
      throw fail(page ? 'Could not download the PDF shown in this tab.' : 'Chrome does not let extensions read this page.', 'unsupported');
    }
    return api('/api/capture', { url: tab.url, pdf: base64(pdf), tags: TAGS });
  }

  report('Saving…');
  const saved = await api('/api/capture', { url: page.url, html: page.html, tags: TAGS });
  if (!saved.result.waiting) return saved;

  // A paper stacks could not get the PDF for itself: fetch it here, as the user.
  // The links come from the page, so they are checked before anything is downloaded.
  const candidates = [...new Set(page.pdfs.filter((u) => mayFetch(u, page.url)).flatMap(variants))].slice(0, MAX_PDF_TRIES);
  saved.pdf = candidates.length ? 'failed' : 'none';
  const route = `/api/items/${encodeURIComponent(saved.result.key)}/pdf`;
  for (const url of candidates) {
    report('Fetching the PDF…');
    const pdf = await fetchPdf(url, page.url);
    if (!pdf) continue;
    try {
      saved.item = await api(route, { pdf: base64(pdf), source: url });
      saved.result.waiting = false;
      saved.pdf = 'fetched';
      break;
    } catch (e) {
      if (e.status !== 409) throw e; // 409: that PDF is not this paper; try the next link
    }
  }
  return saved;
}

function run(tab) {
  const known = jobs.get(tab.id);
  if (known && known.url === tab.url) return known.promise;
  const report = (stage) => chrome.runtime.sendMessage({ type: 'progress', tabId: tab.id, stage }).catch(() => {});
  const promise = capture(tab, report)
    .then((saved) => {
      // A paper still waiting is not remembered, so the next click tries its PDF again.
      if (saved.result.waiting) jobs.delete(tab.id);
      mark(tab.id, saved.result.waiting ? '!' : '✓');
      return saved;
    }, (e) => {
      jobs.delete(tab.id);
      throw e;
    })
    .finally(countWaiting);
  jobs.set(tab.id, { url: tab.url, promise });
  return promise;
}

/** A mark on the button for one tab: saved, or saved but waiting for its PDF. */
function mark(tabId, text) {
  chrome.action.setBadgeText({ tabId, text }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: text === '!' ? '#B97A00' : '#2B57C8' }).catch(() => {});
}

/** The number on the button everywhere else: how many papers wait for their PDF. */
async function countWaiting() {
  try {
    const { count } = await api('/api/waiting');
    await chrome.action.setBadgeBackgroundColor({ color: '#596070' });
    await chrome.action.setBadgeText({ text: count ? String(count) : '' });
  } catch { /* stacks is not running; leave the number as it is */ }
}

chrome.runtime.onMessage.addListener((msg, sender, respond) => {
  // Only this extension's own popup gives orders: never a script running in a web page.
  if (sender.id !== chrome.runtime.id || sender.tab) return false;
  if (msg.type === 'capture') {
    run(msg.tab).then((saved) => respond({ saved }), (e) => respond({ error: { message: e.message, kind: e.kind || null } }));
    return true; // respond later
  }
  if (msg.type === 'forget') {
    jobs.delete(msg.tabId);
    chrome.action.setBadgeText({ tabId: msg.tabId, text: null }).catch(() => {});
    countWaiting();
  }
  return false;
});

chrome.tabs.onRemoved.addListener((tabId) => jobs.delete(tabId));
chrome.runtime.onInstalled.addListener(countWaiting);
chrome.runtime.onStartup.addListener(countWaiting);
