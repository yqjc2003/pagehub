const message = (key) => chrome.i18n.getMessage(key);

async function capture(tab) {
  if (!/^https?:\/\//i.test(tab?.url || '')) throw Error(message('unsupported'));
  const url = new URL(tab.url);
  const readPage = async () => (await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ['capture-page.js'] }))[0].result;
  let page = await readPage();
  if (!page || page.state === 'loading' || page.state === 'waiting') throw Error(message('loading'));
  if (page.state === 'verification') throw Error(message('verification'));
  if (page.state === 'deleted') throw Error(message('deleted'));
  if (page.error) throw Error(page.error);
  if (page.url !== url.href) throw Error(message('urlChanged'));
  const [{ result: preparation }] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ['prepare-page.js'] });
  if (!preparation || preparation.changed) throw Error(message('urlChanged'));
  page = await readPage();
  if (!page || page.state || page.error || page.url !== url.href) throw Error(page?.error || message('pageChanged'));
  page.incomplete = preparation.incomplete;
  const payload = { url: url.href, page };
  if (new TextEncoder().encode(JSON.stringify(payload)).length > 32 * 1024 * 1024) throw Error(message('tooLarge'));
  let result;
  try { result = await chrome.runtime.sendNativeMessage('tech.sxyicheng.pagehub', payload); }
  catch { throw Error(message('unavailable')); }
  if (!result?.ok) throw Error(result?.error || message('failed'));
  const data = result.data;
  return data.status === 'exists' ? message('exists') : data.warning || message('saved');
}
async function captureAndReport(tab) {
  const tabId = tab?.id;
  const badge = (text, title, color) => {
    if (tabId === undefined) return;
    chrome.action.setBadgeText({ tabId, text });
    chrome.action.setBadgeBackgroundColor({ tabId, color });
    chrome.action.setTitle({ tabId, title });
  };
  badge('…', message('capturing'), '#666666');
  try { badge('✓', await capture(tab), '#23834b'); }
  catch (error) { badge('!', error.message || message('failed'), '#b42318'); }
}
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: 'capture', title: message('captureMenu'), contexts: ['page'] });
});
chrome.action.onClicked.addListener(captureAndReport);
chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId === 'capture') captureAndReport(tab);
});
