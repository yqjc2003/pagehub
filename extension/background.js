// Firefox exposes Promise-based APIs through browser.
const api = globalThis.browser ?? chrome;
const message = (key) => api.i18n.getMessage(key);
const NATIVE_HOST = 'tech.sxyicheng.pagehub';
const ARTICLE_LIMIT = 2 * 1024 * 1024;
const MESSAGE_LIMIT = 32 * 1024 * 1024;
const byteLength = value => new TextEncoder().encode(value).length;
const errorTitle = error => error?.message || message('failed');

// Match the desktop's UTF-8 byte limits at every browser capture entry point.
// JavaScript String.length counts UTF-16 code units, not the on-wire body size.
function validatePageSize(page) {
  if ([page.html, page.readme].some(value => typeof value === 'string' && byteLength(value) > ARTICLE_LIMIT)) {
    throw Error(message('articleTooLarge'));
  }
  if ((typeof page.metadata === 'string' && byteLength(page.metadata) > 384_000) ||
      (typeof page.text === 'string' && byteLength(page.text) > 24_000)) {
    throw Error(message('tooLarge'));
  }
}

// X can lose or withhold its temporary activeTab grant. Request only its
// current HTTPS origin, from the user's explicit capture gesture, so updates
// do not require a new mandatory permission for all sites. A refusal can
// still use activeTab when the browser granted it.
function xOrigin(url) {
  try {
    const parsed = new URL(url);
    return parsed.protocol === 'https:' && !parsed.port && /^(?:www\.|mobile\.)?(?:x\.com|twitter\.com)$/i.test(parsed.hostname)
      ? parsed.origin + '/*' : null;
  } catch { return null; }
}

async function requestXAccess(url) {
  const origin = xOrigin(url);
  if (!origin || !api.permissions?.request) return;
  try { await api.permissions.request({ origins: [origin] }); }
  catch { /* The user or browser may decline; still try activeTab. */ }
}

async function executeCaptureScript(url, options) {
  try { return await api.scripting.executeScript(options); }
  catch (error) {
    const detail = error?.message || String(error);
    if (/cannot access contents of|must request permission to access|missing host permission|permission denied to access|does not have (?:host )?permission to access/i.test(detail)) {
      throw Error(message(xOrigin(url) ? 'xAccessDenied' : 'siteAccessDenied'));
    }
    throw error;
  }
}

function projectFor(url) {
  const host = url.hostname.replace(/^www\./, '');
  const path = url.pathname.slice(1).replace(/\/$/, '');
  const parts = path.split('/');
  if (!parts.every(part => /^[\w.-]+$/.test(part))) return null;
  const [owner] = parts;
  const base = url.origin + '/' + path;
  const project = (raw, selector) => ({ title: path, raw, selector });
  if (host === 'huggingface.co') {
    const card = ['datasets', 'spaces'].includes(owner);
    const shortName = parts.length === (card ? 2 : 1);
    if (!shortName && parts.length !== (card ? 3 : 2)) return null;
    if (/^(?:models|docs|blog|papers|collections|organizations|settings|join|login|tasks|learn|pricing|posts|search|api|chat|community|groups|enterprise|jobs|notifications|new|trending|inference|datasets-server)$/.test(owner)) return null;
    return { ...project([base + '/raw/main/README.md'], '.model-card, .dataset-card, [data-target="ModelCard"]'), shortName };
  }
  if (parts.length < 2 || /^(?:settings|login|signup|orgs|users|explore|topics|marketplace|search|features|sponsors|notifications|pulls|issues|new|apps|about|collections|events|codespaces|site|enterprise|groups|dashboard|help|admin|api|organizations|projects|discover|account|-)$/.test(owner)) return null;
  if (host === 'gitlab.com' && !parts.includes('-')) {
    return project([base + '/-/raw/HEAD/README.md'], '#readme .md, .readme-holder .md, [data-testid="readme-content"]');
  }
  if (parts.length !== 2) return null;
  switch (host) {
    case 'github.com':
      return project([
        'https://api.github.com/repos/' + path + '/readme',
        'https://raw.githubusercontent.com/' + path + '/HEAD/README.md',
      ], '#readme article, #readme .markdown-body, .repository-content article.markdown-body, [data-testid="readme"] article, main article.markdown-body.entry-content[itemprop="text"]');
    case 'gitee.com':
      return project([base + '/raw/master/README.md', base + '/raw/main/README.md'], '#git-readme .markdown-body, #readme .markdown-body, .git-readme .markdown-body');
    case 'codeberg.org':
      return project([base + '/raw/branch/main/README.md', base + '/raw/branch/master/README.md'], '#readme .markup, .readme .markup');
    case 'bitbucket.org':
      return project([base + '/raw/HEAD/README.md'], '#readme .markup, [data-testid="readme"]');
    default:
      return null;
  }
}

// Runs in the active tab so same-origin requests can use its existing session.
async function readProject(project, url) {
  if (location.href !== url) return { url: location.href };
  // A short Hub name can also be an account. Only projects have a files tab.
  if (project.shortName && !document.querySelector(`a[href^="/${project.title}/tree/"], a[href^="/${project.title}/blob/"]`)) {
    return { url, ordinary: true };
  }
  if (location.hostname === 'gitlab.com' && document.body?.dataset.page?.startsWith('groups:')) {
    return { url, ordinary: true };
  }
  const page = { url, title: project.title, html: '', metadata: '', text: '', readme: '' };
  for (const raw of project.raw) {
    if (location.href !== url) return { url: location.href };
    try {
      const headers = raw.startsWith('https://api.github.com/') ? { Accept: 'application/vnd.github.raw+json' } : {};
      const response = await fetch(raw, { headers, signal: AbortSignal.timeout(8000) });
      if (!response.ok || !/^(?:text\/(?:plain|markdown|x-markdown)|application\/(?:octet-stream|vnd\.github\.raw\+json))\b/i.test(response.headers.get('content-type') || '')) continue;
      const body = await response.text();
      if (body.trim() && !/^\s*(?:<!doctype html|<html\b)/i.test(body)) {
        return { ...page, readme: body, url: location.href };
      }
    } catch { /* Try the next branch or the rendered README. */ }
  }
  const root = document.querySelector(project.selector);
  if (!root?.textContent.trim()) return { url: location.href, error: chrome.i18n.getMessage('readmeUnavailable') };
  const clone = root.cloneNode(true);
  clone.querySelectorAll('script,style,button,nav,form,iframe,[hidden],[aria-hidden="true"]').forEach(el => el.remove());
  clone.querySelectorAll('a[href],img[src]').forEach(el => {
    const attr = el.tagName === 'IMG' ? 'src' : 'href';
    el.setAttribute(attr, el[attr]);
  });
  return { ...page, html: clone.outerHTML, url: location.href };
}

async function capture(tab) {
  if (!/^https?:\/\//i.test(tab?.url || '')) throw Error(message('unsupported'));
  const url = new URL(tab.url);
  await requestXAccess(url.href);
  const project = projectFor(url);
  let page;
  if (project) {
    const [capture] = await executeCaptureScript(url.href, {
      target: { tabId: tab.id }, func: readProject, args: [project, url.href],
    });
    page = capture?.result;
    if (!page || page.url !== url.href) throw Error(message('urlChanged'));
    if (page.error) throw Error(page.error);
  }
  if (!project || page.ordinary) {
    const snapshot = async () => (await executeCaptureScript(url.href, { target: { tabId: tab.id }, files: ['capture-page.js'] }))[0]?.result;
    const readPage = async () => {
      let result = await snapshot();
      if (xOrigin(url.href) && /^\/[^/]+\/status\/\d+(?:\/|$)/i.test(url.pathname)) {
        for (let attempt = 0; attempt < 12 && ['loading', 'waiting'].includes(result?.state); attempt++) {
          await new Promise(resolve => setTimeout(resolve, 500));
          result = await snapshot();
        }
      }
      return result;
    };
    page = await readPage();
    if (!page || page.state === 'loading' || page.state === 'waiting') throw Error(message('loading'));
    if (page.state === 'verification') throw Error(message('verification'));
    if (page.state === 'deleted') throw Error(message('deleted'));
    if (page.error) throw Error(page.error);
    if (page.url !== url.href) throw Error(message('urlChanged'));
    if (!page.readyToSave) {
      const [prepared] = await executeCaptureScript(url.href, { target: { tabId: tab.id }, files: ['prepare-page.js'] });
      const preparation = prepared?.result;
      if (!preparation || preparation.changed) throw Error(message('urlChanged'));
      page = await readPage();
      if (!page || page.state || page.error || page.url !== url.href) throw Error(page?.error || message('pageChanged'));
      page.incomplete = preparation.incomplete;
    }
    delete page.readyToSave;
  }
  return savePage(url.href, page);
}

// A one-shot native message can kill its host after the first reply. Keep
// the port until the host exits, but resolve as soon as the capture is durable.
const capturePorts = new Set();
function sendCapture(payload) {
  return new Promise((resolve, reject) => {
    let port;
    try {
      port = api.runtime.connectNative(NATIVE_HOST);
      capturePorts.add(port);
      port.onMessage.addListener(resolve);
      port.onDisconnect.addListener(() => {
        capturePorts.delete(port);
        reject(api.runtime.lastError || port.error);
      });
      port.postMessage(payload);
    } catch (error) {
      if (port) {
        capturePorts.delete(port);
        try { port.disconnect(); } catch { /* It may already be closed. */ }
      }
      reject(error);
    }
  });
}

async function nativeReceipt(payload, send) {
  let result;
  try { result = await send(payload); }
  catch { throw Error(message('unavailable')); }
  if (result?.ok !== true) throw Error(result?.error || message('failed'));
  return result.data;
}

async function savePage(url, page) {
  validatePageSize(page);
  const payload = { url, page };
  if (byteLength(JSON.stringify(payload)) > MESSAGE_LIMIT) throw Error(message('tooLarge'));
  const data = await nativeReceipt(payload, sendCapture);
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw Error(message('failed'));
  return data.status === 'exists' ? message('exists') : data.warning || message('saved');
}
async function captureInspiration(info, tab) {
  const url = info.frameUrl || info.pageUrl || tab?.url || '';
  if (!/^https?:\/\//i.test(url)) throw Error(message('unsupported'));
  const selection = (info.selectionText || '').trim();
  if (!selection || Array.from(selection).length > 10000) throw Error(message('inspirationEmpty'));
  await nativeReceipt({ kind: 'inspiration', url, title: tab?.title || '', selection },
    payload => api.runtime.sendNativeMessage(NATIVE_HOST, payload));
  return message('inspirationSaved');
}

function badge(tab, text, title, color) {
  const tabId = tab?.id;
  if (tabId === undefined) return;
  // A tab can close while a durable capture is processing. Toolbar failures
  // must not cancel capture or become unhandled Promise rejections.
  for (const [method, details] of [
    ['setBadgeText', { tabId, text }],
    ['setBadgeBackgroundColor', { tabId, color }],
    ['setTitle', { tabId, title }],
  ]) {
    try { Promise.resolve(api.action[method](details)).catch(() => {}); }
    catch { /* The tab or toolbar is no longer available. */ }
  }
}

// Prevent an older, slower page capture from overwriting the latest status
// when the same tab starts another capture or inspiration.
const latestCapture = new Map();
async function captureAndReport(tab, operation = capture) {
  const tabId = tab?.id;
  const token = Symbol();
  if (tabId !== undefined) latestCapture.set(tabId, token);
  const report = (text, title, color) => {
    if (latestCapture.get(tabId) === token) badge(tab, text, title, color);
  };
  report('…', message('capturing'), '#666666');
  try {
    const title = await operation(tab);
    report('✓', title, '#23834b');
    return { ok: true, title };
  } catch (error) {
    const title = errorTitle(error);
    report('!', title, '#b42318');
    return { ok: false, title };
  } finally {
    if (latestCapture.get(tabId) === token) latestCapture.delete(tabId);
  }
}

async function startPicker(tab, frameId) {
  try {
    if (frameId || !/^https?:\/\//i.test(tab?.url || '')) throw Error(message('pickerUnsupported'));
    await requestXAccess(tab.url);
    await executeCaptureScript(tab.url, {
      target: { tabId: tab.id }, files: ['capture-element.js', 'pick-element.js'],
    });
  } catch (error) {
    badge(tab, '!', errorTitle(error), '#b42318');
  }
}

// A user can spend longer selecting an element than the MV3 worker stays alive.
// Wake it only on confirmation, never fall back to capturing the whole page.
api.runtime.onMessage.addListener((request, sender, respond) => {
  if (request?.type !== 'capture-element' || sender.id !== api.runtime.id || sender.frameId !== 0 || !sender.tab) return;
  captureAndReport(sender.tab, async (tab) => {
    const { url, title, html } = request;
    if (!/^https?:\/\//i.test(url) || url !== tab.url || url !== sender.url) throw Error(message('urlChanged'));
    if (!html || !title) throw Error(message('pickerEmpty'));
    return savePage(url, { url, title, html, text: '', metadata: '', selectedElement: true });
  }).then(respond);
  return true;
});

api.runtime.onInstalled.addListener(() => {
  api.contextMenus.create({ id: 'capture', title: message('captureMenu'), contexts: ['page'] });
  api.contextMenus.create({
    id: 'capture-element', title: message('captureElementMenu'), contexts: ['page', 'link', 'image', 'selection'],
    documentUrlPatterns: ['http://*/*', 'https://*/*'],
  });
  api.contextMenus.create({
    id: 'capture-inspiration', title: message('captureInspirationMenu'), contexts: ['selection'],
    documentUrlPatterns: ['http://*/*', 'https://*/*'],
  });
});
api.action.onClicked.addListener(tab => captureAndReport(tab));
api.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId === 'capture') return captureAndReport(tab);
  if (info.menuItemId === 'capture-element') return startPicker(tab, info.frameId);
  if (info.menuItemId === 'capture-inspiration') return captureAndReport(tab, () => captureInspiration(info, tab));
});
