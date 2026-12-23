import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { describe, expect, it } from 'vitest';

const script = readFileSync('src-tauri/src/browser_capture.js', 'utf8');

function capture(path: string, loginButton = false, hasPost = false) {
  const location = new URL(path, 'https://x.com');
  const post = {
    innerText: '测试帖子',
    querySelectorAll: () => [{
      href: location.href,
      querySelector: () => true,
      closest: () => post,
    }],
    cloneNode: () => ({ outerHTML: '<article>测试帖子</article>', querySelectorAll: () => [] }),
  };
  const document = {
    readyState: 'complete',
    title: 'X',
    body: { innerText: 'X' },
    querySelector: () => null,
    querySelectorAll(selector: string) {
      if (selector.includes('loginButton') && loginButton) return [{ getClientRects: () => [1] }];
      if (selector.includes('data-testid="tweet"') && hasPost) return [post];
      return [];
    },
  };
  return runInNewContext(script, { location, document, URL });
}

describe('收录窗口', () => {
  it('识别没有密码框的登录流程', () => {
    expect(capture('/i/flow/login').state).toBe('verification');
  });
  it('区分加载中的帖子和登录提示', () => {
    expect(capture('/user/status/123').state).toBe('waiting');
    expect(capture('/user/status/123', true)).toMatchObject({ state: 'verification', xLogin: true });
  });
  it('可以阅读目标帖子时忽略登录入口', () => {
    expect(capture('/user/status/123', true, true).text).toBe('测试帖子');
  });
});
