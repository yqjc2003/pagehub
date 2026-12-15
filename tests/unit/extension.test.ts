import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { describe, expect, it, vi } from 'vitest';

const read = (path: string) => readFileSync(new URL(`../../${path}`, import.meta.url), 'utf8');
const manifest = JSON.parse(read('extension/manifest.json'));
const script = read('extension/background.js');

describe('Edge 扩展', () => {
  it('允许商店版扩展连接桌面收录程序', () => {
    const id = 'phnicdbfpkjcbfgfbgijaaclmfncibdk';
    expect(read('src-tauri/src/main.rs')).toContain(`https://microsoftedge.microsoft.com/addons/detail/${id}`);
    const host = read('src-tauri/installer-hooks.nsh').match(/FileWrite \$0 '(.+)'/)![1];
    expect(JSON.parse(host).allowed_origins).toContain(`chrome-extension://${id}/`);
  });

  it.each(['zh_CN', 'en_US'])('在 %s 下解析清单、菜单及收录提示', async (locale) => {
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
    const chrome = {
      i18n: { getMessage: (key: string) => messages[key].message },
      runtime: { onInstalled: { addListener: (fn: () => void) => fn() }, sendNativeMessage },
      action: { onClicked, setTitle, setBadgeBackgroundColor: vi.fn(), setBadgeText: vi.fn() },
      contextMenus: { create, onClicked: { addListener: vi.fn() } },
      scripting: { executeScript: async () => [{ result: { url } }] },
    };
    runInNewContext(script, { chrome, URL, TextEncoder });
    expect(create.mock.calls[0][0].title).toBe(locale === 'zh_CN' ? '收录' : 'Save to PageHub');
    const click = onClicked.addListener.mock.calls[0][0];
    await click({ id: 1, url: 'edge://settings/' });
    expect(sendNativeMessage).not.toHaveBeenCalled();
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.unsupported.message });
    await click({ id: 1, url });
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.saved.message });
    sendNativeMessage.mockRejectedValueOnce(new Error());
    await click({ id: 1, url });
    expect(setTitle).toHaveBeenLastCalledWith({ tabId: 1, title: messages.unavailable.message });
  });
});
