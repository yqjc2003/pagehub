import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { describe, expect, it, vi } from 'vitest';

const read = (path: string) => readFileSync(new URL(`../../${path}`, import.meta.url), 'utf8');
const manifest = JSON.parse(read('extension/manifest.json'));
const script = read('extension/background.js');

function nativeApi(sendNativeMessage: (host: string, payload: unknown) => Promise<unknown>) {
  return {
    sendNativeMessage,
    connectNative(host: string) {
      let reply: (value: unknown) => void;
      let disconnect: () => void;
      return {
        onMessage: { addListener(fn: typeof reply) { reply = fn; } },
        onDisconnect: { addListener(fn: typeof disconnect) { disconnect = fn; } },
        disconnect() { disconnect(); },
        postMessage(payload: unknown) { sendNativeMessage(host, payload).then(reply, disconnect); },
      };
    },
  };
}

describe('浏览器扩展', () => {
  it.each([
    [true, false, true],
    [false, false, false],
    [true, true, false],
  ])('根据文章图片加载状态 %s 和动态占位 %s 判断能否直接发送', (complete, loading, expected) => {
    const root = {
      innerText: '文章正文',
      matches: () => true,
      querySelector: () => loading ? {} : null,
      querySelectorAll: (selector: string) => selector === 'img' ? [{ complete, naturalWidth: 300 }] : [],
      cloneNode: () => ({ outerHTML: '<article>文章正文</article>', querySelectorAll: () => [] }),
    };
    const document = {
      readyState: 'complete', title: '文章',
      querySelector: (selector: string) => selector === 'article' ? root : null,
      querySelectorAll: (selector: string) => selector === 'article' ? [root] : [],
    };
    const location = new URL('https://example.com/article');
    const page = runInNewContext(read('extension/capture-page.js'), { location, document, URL });
    expect(page.readyToSave).toBe(expected);
  });

  it('完整文章只抓取一次，收到本机确认就显示成功，后台完成前保持端口', async () => {
    const url = 'https://example.com/article';
    const page = { url, title: '文章', html: '<article>正文</article>' };
    const executeScript = vi.fn().mockResolvedValue([{ result: { ...page, readyToSave: true } }]);
    const send = vi.fn().mockResolvedValue({ ok: true, data: { status: 'created' } });
    const listener = { addListener: vi.fn() };
    const chrome = {
      runtime: { onInstalled: listener, onMessage: listener, ...nativeApi(send) },
      i18n: { getMessage: (key: string) => key },
      action: { onClicked: listener }, contextMenus: { onClicked: listener }, scripting: { executeScript },
    };
    const { capture, capturePorts } = runInNewContext(script + '\n({ capture, capturePorts })', { chrome, URL, TextEncoder });
    await expect(capture({ id: 1, url })).resolves.toBe('saved');
    expect(executeScript).toHaveBeenCalledTimes(1);
    expect(send).toHaveBeenCalledExactlyOnceWith('tech.sxyicheng.pagehub', { url, page });
    expect(capturePorts.size).toBe(1);
    [...capturePorts][0].disconnect();
    expect(capturePorts.size).toBe(0);
  });
  it('Firefox 安装和卸载使用独立的本地通信配置，且只允许上架 ID', () => {
    const hooks = read('src-tauri/installer-hooks.nsh');
    const id = read('scripts/pack-extension.ps1').match(/id = '([^']+@[^']+)'/)![1];
    const host = JSON.parse(hooks.match(/FileWrite \$0 '(.+"allowed_extensions".+)'/)![1]);
    expect(host.allowed_extensions).toEqual([id]);
    expect(host.path).toBe('pagehub-native.exe');
    const key = 'HKCU "Software\\Mozilla\\NativeMessagingHosts\\' + host.name + '"';
    expect(hooks).toContain('WriteRegStr ' + key + ' "" "$INSTDIR\\pagehub-firefox.json"');
    expect(hooks).toContain('DeleteRegKey ' + key);
  });
  it.each([
    ['chrome', 'https://chromewebstore.google.com/detail/kdifiohjoggipnfbbhkhlkdkomaekajj'],
    ['edge', 'https://microsoftedge.microsoft.com/addons/detail/phnicdbfpkjcbfgfbgijaaclmfncibdk'],
    ['firefox', 'https://addons.mozilla.org/firefox/addon/pagehub/'],
  ])('%s 的客户端和官网均提供对应商店的安装入口', (browser, url) => {
    expect(read('src/index.html')).toContain(`data-browser="${browser}"`);
    expect(read('src-tauri/src/main.rs')).toContain(url);
    expect(read('website/index.html')).toContain(`href="${url}"`);
    if (browser === 'firefox') return; // Firefox 使用独立的 allowed_extensions 配置。
    const id = url.split('/').pop();
    const host = read('src-tauri/installer-hooks.nsh').match(/FileWrite \$0 '(.+)'/)![1];
    expect(JSON.parse(host).allowed_origins).toContain(`chrome-extension://${id}/`);
  });

  it.each([
    ['zh_CN', 'chrome'], ['en_US', 'chrome'],
    ['zh_CN', 'browser'], ['en_US', 'browser'],
  ])('在 %s 下通过 %s 解析清单、菜单及收录提示', async (locale, namespace) => {
    const path = `_locales/${locale}/messages.json`;
    const messages = JSON.parse(read(`extension/${path}`));
    expect(read('src-tauri/build.rs')).toContain(path);
    expect(manifest.default_locale).toBe('zh_CN');
    for (const field of [manifest.name, manifest.description, manifest.action.default_title]) {
      const key = field.match(/^__MSG_(\w+)__$/)?.[1];
      expect(messages[key]?.message).toBeTruthy();
    }
    const url = 'https://example.com/';
    const create = vi.fn();
    const setTitle = vi.fn();
    const sendNativeMessage = vi.fn().mockResolvedValue({ ok: true, data: { status: 'created' } });
    const onClicked = { addListener: vi.fn() };
    const menuClicked = { addListener: vi.fn() };
    const executeScript = vi.fn(async (_details: { files: string[] }) => [{ result: { url } }]);
    const chrome = {
      i18n: { getMessage: (key: string) => messages[key].message },
      runtime: { onInstalled: { addListener: (fn: () => void) => fn() }, onMessage: { addListener: vi.fn() }, ...nativeApi(sendNativeMessage) },
      action: { onClicked, setTitle, setBadgeBackgroundColor: vi.fn(), setBadgeText: vi.fn() },
      contextMenus: { create, onClicked: menuClicked },
      scripting: { executeScript },
    };
    runInNewContext(script, { [namespace]: chrome, URL, TextEncoder });
    expect(create.mock.calls[0][0].title).toBe(locale === 'zh_CN' ? '收录' : 'Save to PageHub');
    expect(create.mock.calls[1][0]).toMatchObject({
      id: 'capture-element',
      title: locale === 'zh_CN' ? '收录指定元素' : 'Save a specific element',
    });
    expect(create.mock.calls[2][0]).toMatchObject({
      id: 'capture-inspiration', contexts: ['selection'],
      title: locale === 'zh_CN' ? '收录为灵感' : 'Save as inspiration',
    });
    for (const match of read('extension/pick-element.js').matchAll(/(?:message|button)\('(\w+)'/g)) {
      expect(messages[match[1]]?.message).toBeTruthy();
    }
    const click = onClicked.addListener.mock.calls[0][0];
    await click({ id: 1, url: 'edge://settings/' });
    expect(sendNativeMessage).not.toHaveBeenCalled();
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.unsupported.message });
    await click({ id: 1, url });
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.saved.message });
    await menuClicked.addListener.mock.calls[0][0]({ menuItemId: 'capture' }, { id: 1, url });
    const ordinary = [['capture-page.js'], ['prepare-page.js'], ['capture-page.js']];
    expect(executeScript.mock.calls.map(([details]) => details.files)).toEqual([...ordinary, ...ordinary]);
    expect(sendNativeMessage.mock.calls[1][1].page).not.toHaveProperty('selectedElement');
    sendNativeMessage.mockRejectedValueOnce(new Error());
    await click({ id: 1, url });
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.unavailable.message });
    const onMenu = menuClicked.addListener.mock.calls[0][0];
    await onMenu({ menuItemId: 'capture-inspiration', pageUrl: url, selectionText: '  摘录 <b>  ' }, { id: 1, url, title: '来源页面' });
    expect(sendNativeMessage).toHaveBeenLastCalledWith('tech.sxyicheng.pagehub', {
      kind: 'inspiration', url, title: '来源页面', selection: '摘录 <b>',
    });
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.inspirationSaved.message });
    const count = sendNativeMessage.mock.calls.length;
    await onMenu({ menuItemId: 'capture-inspiration', pageUrl: url, selectionText: '  ' }, { id: 1, url });
    expect(sendNativeMessage).toHaveBeenCalledTimes(count);
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.inspirationEmpty.message });
    // Only selected text is sent; there is no full-page script or AI capture.
    expect(executeScript.mock.calls.map(([details]) => details.files)).toEqual([...ordinary, ...ordinary, ...ordinary]);
  });
});

describe('收录传输边界与并发状态', () => {
  const url = 'https://example.com/article';
  const tab = { id: 1, url };
  function setup() {
    const listener = { addListener: vi.fn() };
    const page = { url, title: '文章', html: '<p>正文</p>', text: '', metadata: '', readyToSave: true };
    const executeScript = vi.fn().mockResolvedValue([{ result: page }]);
    const send = vi.fn().mockResolvedValue({ ok: true, data: { status: 'created' } });
    const action = {
      onClicked: listener, setBadgeText: vi.fn(), setBadgeBackgroundColor: vi.fn(), setTitle: vi.fn(),
    };
    const runtime = { onInstalled: listener, onMessage: listener, ...nativeApi(send) };
    const chrome = {
      runtime, action, i18n: { getMessage: (key: string) => key },
      contextMenus: { onClicked: listener }, scripting: { executeScript },
    };
    const functions = runInNewContext(script + '\n({ capture, captureAndReport, capturePorts, savePage, latestCapture })', { chrome, URL, TextEncoder });
    return { ...functions, page, executeScript, send, action, runtime };
  }

  it('整篇收录以 UTF-8 字节计量正文，不把过大中文正文交给本机', async () => {
    const task = setup();
    task.page.html = '文'.repeat(Math.floor(2 * 1024 * 1024 / 3) + 1);
    await expect(task.capture(tab)).rejects.toThrow('articleTooLarge');
    expect(task.send).not.toHaveBeenCalled();
    task.page.html = 'x'.repeat(2 * 1024 * 1024);
    // The first capture deletes readyToSave; subsequent calls use a fresh payload.
    task.page.readyToSave = true;
    await expect(task.capture(tab)).resolves.toBe('saved');
    expect(task.send).toHaveBeenCalledTimes(1);
  });

  it('校验其他浏览器正文入口、文本和元数据与 Rust 限制一致', async () => {
    const task = setup();
    await expect(task.savePage(url, { readme: '文'.repeat(699051) })).rejects.toThrow('articleTooLarge');
    await expect(task.savePage(url, { metadata: '文'.repeat(128001) })).rejects.toThrow('tooLarge');
    await expect(task.savePage(url, { text: '文'.repeat(8001) })).rejects.toThrow('tooLarge');
    expect(task.send).not.toHaveBeenCalled();
  });

  it('关闭标签页造成的同步或异步徽标错误不影响收录', async () => {
    const task = setup();
    task.action.setBadgeText.mockRejectedValue(new Error('No tab with id'));
    task.action.setTitle.mockImplementation(() => { throw new Error('No tab with id'); });
    await expect(task.captureAndReport(tab)).resolves.toEqual({ ok: true, title: 'saved' });
    expect(task.send).toHaveBeenCalledTimes(1);
  });

  it('同一标签页第二次收录的结果不被先前的慢操作覆盖', async () => {
    const task = setup();
    let completeFirst!: (title: string) => void;
    const first = task.captureAndReport(tab, () => new Promise(resolve => { completeFirst = resolve; }));
    const second = task.captureAndReport(tab, async () => 'second');
    await expect(second).resolves.toEqual({ ok: true, title: 'second' });
    completeFirst('first');
    await expect(first).resolves.toEqual({ ok: true, title: 'first' });
    expect(task.action.setTitle).toHaveBeenLastCalledWith({ tabId: tab.id, title: 'second' });
    expect(task.latestCapture.size).toBe(0);
  });

  it('本机回复缺少数据或异常断开时，显示可读错误，不产生虚假成功', async () => {
    const task = setup();
    task.send.mockResolvedValueOnce({ ok: true });
    await expect(task.savePage(url, task.page)).rejects.toThrow('failed');
    task.send.mockRejectedValueOnce(new Error('closed'));
    await expect(task.savePage(url, task.page)).rejects.toThrow('unavailable');
    const lastPort = [...task.capturePorts][0];
    lastPort.disconnect();
    expect(task.capturePorts.size).toBe(0);
  });

  it('发送失败且端口已关闭时仍释放端口并统一为连接错误', async () => {
    const task = setup();
    vi.spyOn(task.runtime, 'connectNative').mockImplementation(() => ({
      onMessage: { addListener: vi.fn() }, onDisconnect: { addListener: vi.fn() },
      postMessage() { throw new Error('Port closed'); },
      disconnect() { throw new Error('Already disconnected'); },
    }));
    await expect(task.savePage(url, task.page)).rejects.toThrow('unavailable');
    expect(task.capturePorts.size).toBe(0);
  });
});

describe('收录指定元素', () => {
  function setup() {
    const tab = { id: 3, url: 'https://github.com/user/project' };
    const sender = { id: 'test', url: tab.url, tab, frameId: 0 };
    const request = { type: 'capture-element', url: tab.url, title: '片段', html: '<p>正文</p>' };
    const executeScript = vi.fn().mockResolvedValue([]);
    const sendNativeMessage = vi.fn().mockResolvedValue({ ok: true, data: { status: 'created' } });
    const onClicked = { addListener: vi.fn() };
    const onMessage = { addListener: vi.fn() };
    const chrome = {
      i18n: { getMessage: (key: string) => key },
      runtime: { id: 'test', onInstalled: { addListener: vi.fn() }, onMessage, ...nativeApi(sendNativeMessage) },
      action: { onClicked: { addListener: vi.fn() }, setTitle: vi.fn(), setBadgeBackgroundColor: vi.fn(), setBadgeText: vi.fn() },
      contextMenus: { onClicked }, scripting: { executeScript },
    };
    runInNewContext(script, { chrome, URL, TextEncoder });
    const click = onClicked.addListener.mock.calls[0][0];
    const receive = onMessage.addListener.mock.calls[0][0];
    const confirm = () => new Promise(resolve => expect(receive(request, sender, resolve)).toBe(true));
    return { tab, sender, request, executeScript, sendNativeMessage, click, receive, confirm };
  }

  it('仅在新菜单点击时加载选择器，确认后直接保存选区，不读取 README 或滚动页面', async () => {
    const { tab, executeScript, sendNativeMessage, click, confirm } = setup();
    await click({ menuItemId: 'capture-element' }, tab);
    expect(executeScript).toHaveBeenCalledExactlyOnceWith({
      target: { tabId: tab.id }, files: ['capture-element.js', 'pick-element.js'],
    });
    expect(sendNativeMessage).not.toHaveBeenCalled();
    await expect(confirm()).resolves.toEqual({ ok: true, title: 'saved' });
    expect(sendNativeMessage).toHaveBeenCalledExactlyOnceWith('tech.sxyicheng.pagehub', {
      url: tab.url, page: { url: tab.url, title: '片段', html: '<p>正文</p>', text: '', metadata: '', selectedElement: true },
    });
    expect(executeScript).toHaveBeenCalledTimes(1);
    for (const file of executeScript.mock.calls[0][0].files) {
      expect(read('scripts/pack-extension.ps1')).toContain(file);
      expect(read('src-tauri/build.rs')).toContain(file);
    }
  });

  it('拒绝非主页面、空选区、超限正文和地址变化，不回退到整页收录', async () => {
    const { sender, request, sendNativeMessage, executeScript, receive, confirm } = setup();
    expect(receive(request, { ...sender, frameId: 1 }, vi.fn())).toBeUndefined();
    expect(receive(request, { ...sender, id: 'other' }, vi.fn())).toBeUndefined();
    request.html = '';
    await expect(confirm()).resolves.toEqual({ ok: false, title: 'pickerEmpty' });
    request.html = '文'.repeat(710000);
    await expect(confirm()).resolves.toEqual({ ok: false, title: 'articleTooLarge' });
    sender.tab.url += '/changed';
    await expect(confirm()).resolves.toEqual({ ok: false, title: 'urlChanged' });
    expect(sendNativeMessage).not.toHaveBeenCalled();
    expect(executeScript).not.toHaveBeenCalled();
  });
});

describe('Project README capture', () => {
  function setup(url: string, response: Response, querySelector: (selector: string) => unknown = () => null) {
    const fetch = vi.fn().mockResolvedValue(response);
    const sendNativeMessage = vi.fn().mockResolvedValue({ ok: true, data: {} });
    const onClicked = { addListener: vi.fn() };
    const executeScript = vi.fn(async ({ func, args }) => [{ result: func ? await func(...args) : { url } }]);
    const chrome = {
      i18n: { getMessage: (key: string) => key },
      runtime: { onInstalled: onClicked, onMessage: { addListener: vi.fn() }, ...nativeApi(sendNativeMessage) },
      action: { onClicked }, contextMenus: { onClicked }, scripting: { executeScript },
    };
    const capture = runInNewContext(script + '\ncapture', {
      chrome, URL, TextEncoder, fetch, AbortSignal, location: { href: url },
      document: { querySelector },
    });
    return { run: () => capture({ id: 1, url }), executeScript, sendNativeMessage, fetch };
  }

  it.each([
    ['github.com/a/b', 'https://api.github.com/repos/a/b/readme'],
    ['gitee.com/a/b', 'https://gitee.com/a/b/raw/master/README.md'],
    ['gitlab.com/a/sub/b', 'https://gitlab.com/a/sub/b/-/raw/HEAD/README.md'],
    ['huggingface.co/a/b', 'https://huggingface.co/a/b/raw/main/README.md'],
    ['huggingface.co/datasets/a/b', 'https://huggingface.co/datasets/a/b/raw/main/README.md'],
    ['huggingface.co/spaces/a/b', 'https://huggingface.co/spaces/a/b/raw/main/README.md'],
  ])('reads only README on %s', async (path, raw) => {
    const url = 'https://' + path + '/?x=1#top';
    const task = setup(url, new Response('# Intro'));
    await task.run();
    expect(task.fetch).toHaveBeenCalledWith(raw, expect.anything());
    expect(task.executeScript).toHaveBeenCalledTimes(1);
    expect(task.sendNativeMessage.mock.calls[0][1].page).toMatchObject({ url, readme: '# Intro', html: '' });
  });

  it('reads the default branch raw README when GitHub rate limits the API', async () => {
    const repo = 'ZhuLinsen/daily_stock_analysis';
    const task = setup('https://github.com/' + repo, new Response('# Intro'));
    task.fetch.mockResolvedValueOnce(new Response(null, { status: 403 }));
    await task.run();
    expect(task.fetch).toHaveBeenNthCalledWith(2, 'https://raw.githubusercontent.com/' + repo + '/HEAD/README.md', expect.anything());
    expect(task.sendNativeMessage.mock.calls[0][1].page.readme).toBe('# Intro');
  });

  it.each(['github.com/a', 'github.com/a/b/issues/2', 'gitlab.com/a/b/-/issues', 'github.com.evil.test/a/b', 'huggingface.co/blog/news'])('keeps normal capture on %s', async path => {
    const task = setup('https://' + path, new Response());
    await task.run();
    expect(task.executeScript.mock.calls[1][0].files).toEqual(['prepare-page.js']);
    expect(task.fetch).not.toHaveBeenCalled();
  });

  it('rejects login HTML without scrolling or saving', async () => {
    const task = setup('https://github.com/a/b', new Response('<html>login</html>'));
    await expect(task.run()).rejects.toThrow('readmeUnavailable');
    expect(task.executeScript).toHaveBeenCalledTimes(1);
    expect(task.sendNativeMessage).not.toHaveBeenCalled();
  });

  it('distinguishes short Hub projects from profiles by the files tab', async () => {
    const profile = setup('https://huggingface.co/author', new Response());
    await profile.run();
    expect(profile.fetch).not.toHaveBeenCalled();
    const model = setup('https://huggingface.co/model', new Response('# Model'), selector => selector.includes('/model/tree/'));
    await model.run();
    expect(model.sendNativeMessage.mock.calls[0][1].page.readme).toBe('# Model');
  });

  it('uses only the rendered README when the API is unavailable', async () => {
    const html = '<article>README</article>';
    const task = setup('https://github.com/a/b', new Response(null, { status: 403 }), selector => selector.includes('article.markdown-body.entry-content') && ({
      textContent: 'README',
      cloneNode: () => ({ outerHTML: html, querySelectorAll: () => [] }),
    }));
    await task.run();
    expect(task.executeScript).toHaveBeenCalledTimes(1);
    expect(task.sendNativeMessage.mock.calls[0][1].page).toMatchObject({ html, readme: '' });
  });
});


describe('X capture host permission', () => {
  const statusUrl = 'https://x.com/zcswl7961/status/2138397329782714693?s=46';
  it('selects the matching X analytics link without a linked timestamp', () => {
    const post = (href: string, innerText: string) => {
      const article = {
        innerText,
        querySelectorAll: (selector: string): unknown[] => selector === 'a[href]'
          ? [{ href, closest: () => article, querySelector: () => null }] : [],
        cloneNode: () => ({ tagName: 'DIV', outerHTML: '<div role="article">' + innerText + '</div>', querySelectorAll: () => [] }),
      };
      return article;
    };
    const posts = [post('/reply/status/123/analytics', 'reply'), post(statusUrl, 'mention')];
    const document = {
      readyState: 'complete', title: 'X', querySelector: () => null,
      querySelectorAll: (selector: string) => selector === 'article, [role="article"]' ? posts : [],
      body: { innerText: '' },
    };
    const snapshot = () => runInNewContext(read('extension/capture-page.js'), { document, location: new URL(statusUrl), URL });
    expect(snapshot().state).toBe('waiting');
    posts.push(post(new URL(statusUrl).pathname + '/analytics', 'target'));
    expect(snapshot()).toMatchObject({
      text: 'target',
      html: '<article data-testid="tweet"><div role="article">target</div></article>',
    });
  });

  it('retries while X renders the target post', async () => {
    const task = setup(statusUrl);
    task.executeScript.mockResolvedValueOnce([{ result: { url: statusUrl, state: 'waiting' } as { url: string } }]);
    await expect(task.click()).resolves.toMatchObject({ ok: true });
    expect(task.executeScript).toHaveBeenCalledTimes(4);
  });
  const denial = 'Cannot access contents of the page. Extension manifest must request permission to access the respective host.';
  function setup(url: string, grant = true, activeTab = false) {
    let allowed = activeTab;
    const tab = { id: 5, url, title: 'Test article' };
    const callbacks = { action: { addListener: vi.fn() }, menu: { addListener: vi.fn() } };
    const request = vi.fn(async () => { allowed ||= grant; return grant; });
    const executeScript = vi.fn(async () => {
      if (!allowed) throw new Error(denial);
      return [{ result: { url } }];
    });
    const sendNativeMessage = vi.fn().mockResolvedValue({ ok: true, data: { status: 'created' } });
    const setTitle = vi.fn();
    const chrome = {
      i18n: { getMessage: (key: string) => key },
      permissions: { request },
      runtime: { onInstalled: { addListener: vi.fn() }, onMessage: { addListener: vi.fn() }, ...nativeApi(sendNativeMessage) },
      action: { onClicked: callbacks.action, setTitle, setBadgeText: vi.fn(), setBadgeBackgroundColor: vi.fn() },
      contextMenus: { onClicked: callbacks.menu }, scripting: { executeScript },
    };
    runInNewContext(script, { chrome, URL, TextEncoder, setTimeout });
    return { tab, request, executeScript, sendNativeMessage, setTitle,
      click: () => callbacks.action.addListener.mock.calls[0][0](tab),
      menu: (menuItemId: string, info = {}) => callbacks.menu.addListener.mock.calls[0][0]({ menuItemId, ...info }, tab) };
  }

  it.each(['x.com', 'www.x.com', 'mobile.x.com', 'twitter.com', 'www.twitter.com', 'mobile.twitter.com'])('requests only the current X origin before reading %s', async host => {
    const origin = 'https://' + host + '/*';
    const task = setup('https://' + host + '/i/article/123');
    expect(manifest.optional_host_permissions).toContain(origin);
    expect(manifest.host_permissions ?? []).toEqual([]);
    await expect(task.click()).resolves.toMatchObject({ ok: true });
    expect(task.request).toHaveBeenCalledExactlyOnceWith({ origins: [origin] });
    expect(task.request.mock.invocationCallOrder[0]).toBeLessThan(task.executeScript.mock.invocationCallOrder[0]);
    expect(task.sendNativeMessage).toHaveBeenCalledTimes(1);
  });

  it('uses activeTab after permission refusal, but never saves a denied page', async () => {
    const fallback = setup('https://x.com/user/status/123', false, true);
    await expect(fallback.click()).resolves.toMatchObject({ ok: true });
    const denied = setup('https://x.com/i/article/123', false);
    await expect(denied.menu('capture')).resolves.toEqual({ ok: false, title: 'xAccessDenied' });
    expect(denied.sendNativeMessage).not.toHaveBeenCalled();
  });

  it('handles an unavailable permission dialog and guards against navigation during permission consent', async () => {
    const fallback = setup('https://x.com/i/article/123', false, true);
    fallback.request.mockRejectedValueOnce(new Error('Permission request must be called during a user gesture'));
    await expect(fallback.click()).resolves.toMatchObject({ ok: true });
    const navigated = setup('https://x.com/i/article/123');
    navigated.executeScript.mockResolvedValueOnce([{ result: { url: 'https://x.com/i/article/456' } }]);
    await expect(navigated.click()).resolves.toEqual({ ok: false, title: 'urlChanged' });
    expect(navigated.sendNativeMessage).not.toHaveBeenCalled();
  });

  it('requests access for a specific element but not for an inspiration or other site', async () => {
    const task = setup('https://x.com/i/article/123');
    await task.menu('capture-element', { frameId: 0 });
    expect(task.request).toHaveBeenCalledExactlyOnceWith({ origins: ['https://x.com/*'] });
    expect(task.executeScript).toHaveBeenCalledTimes(1);
    await task.menu('capture-inspiration', { pageUrl: task.tab.url, selectionText: 'idea' });
    expect(task.request).toHaveBeenCalledTimes(1);
    for (const host of ['example.com', 'x.com.evil.test', 'evilx.com']) {
      const other = setup('https://' + host + '/', false, true);
      await expect(other.click()).resolves.toMatchObject({ ok: true });
      expect(other.request).not.toHaveBeenCalled();
    }
  });

  it('localizes permission denials on other sites without widening access', async () => {
    const other = setup('https://example.com/', false);
    await expect(other.click()).resolves.toEqual({ ok: false, title: 'siteAccessDenied' });
    expect(other.request).not.toHaveBeenCalled();
    expect(other.sendNativeMessage).not.toHaveBeenCalled();
  });
});
