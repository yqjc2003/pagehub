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
  it('滚动到动态增长的微信正文末尾，忽略正文后的无限列表', () => {
    const viewport = {
      scrollHeight: 50000, scrollTop: 0,
      scrollTo({ top }: { top: number }) { this.scrollTop = top; },
    };
    let bottom = 1000;
    const article = {
      textContent: '微信文章', parentElement: viewport,
      getBoundingClientRect: () => ({ bottom: bottom - viewport.scrollTop }),
      querySelectorAll: () => [],
      cloneNode: () => ({ outerHTML: '<div>微信文章</div>', querySelectorAll: () => [] }),
    };
    const poll = () => runInNewContext(script, {
      location: new URL('https://mp.weixin.qq.com/s/example'), URL, window: { innerHeight: 500 },
      document: {
        readyState: 'complete', title: '文章', scrollingElement: viewport,
        querySelector: (selector: string) => selector === '#js_content' ? article : null,
        querySelectorAll: () => [],
      },
    });
    expect(poll().state).toBe('scrolling');
    expect(poll().state).toBe('scrolling');
    bottom += 400;
    expect(poll().state).toBe('scrolling');
    expect(poll()).toMatchObject({ text: '微信文章', incomplete: false });
    expect(viewport.scrollTop).toBe(900);
    viewport.scrollTo = () => {};
    bottom += 300;
    expect(poll().incomplete).toBe(true);
  });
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
