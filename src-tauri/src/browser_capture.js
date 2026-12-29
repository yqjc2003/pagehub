(() => {
  try {
    if (!/^https?:$/.test(location.protocol) || document.readyState === 'loading') return { state: 'loading' };
    const single = (selector) => {
      const nodes = document.querySelectorAll(selector);
      return nodes.length === 1 ? nodes[0] : null;
    };
    const wechatArticle = document.querySelector('#js_content');
    const xStatus = /^(?:www\.|mobile\.)?(?:x\.com|twitter\.com)$/i.test(location.hostname) && /^\/[^/]+\/status\/(\d+)(?:\/|$)/i.exec(location.pathname);
    const xPost = xStatus && [...document.querySelectorAll('article[data-testid="tweet"]')].find(post =>
      [...post.querySelectorAll('a[href]')].some(link => {
        if (!link.querySelector('time') || link.closest('article') !== post) return false;
        try {
          const target = new URL(link.href, location.href);
          const match = /^\/[^/]+\/status\/(\d+)(?:\/|$)/i.exec(target.pathname);
          return /^(?:www\.|mobile\.)?(?:x\.com|twitter\.com)$/i.test(target.hostname) && match?.[1] === xStatus[1];
        } catch { return false; }
      }));
    const bilibili = location.hostname === 'bilibili.com' || location.hostname.endsWith('.bilibili.com');
    const opus = bilibili && /^\/opus\/[^/]+/.test(location.pathname);
    const video = bilibili && /^\/video\/[^/]+/.test(location.pathname);
    const bilibiliRoot = opus ? document.querySelector('.opus-module-content, #read-article-holder') :
      video ? document.querySelector('#v_desc, .video-desc-container') : null;
    const article = xPost || wechatArticle || bilibiliRoot || single('#content_views, #cnblogs_post_body, #read-article-holder, .Post-RichTextContainer, .yuque-doc-content, .ne-viewer-body') || single('[itemprop="articleBody"], .article-content, .post-content, .entry-content') ||
      single('article');
    const root = article || single('main, [role="main"]') || document.body;
    if (!root) return null;
    const deletedNotice = (value) => /^该内容已被发布者删除[。.]?$/.test((value || '').replace(/\s/g, ''));
    if (location.hostname === 'mp.weixin.qq.com' && !wechatArticle?.textContent.trim() &&
      (deletedNotice(document.body?.innerText) || [...document.querySelectorAll('.weui-msg__title, .weui-msg__desc, .msg_title')].some(node => deletedNotice(node.innerText)))) {
      return { state: 'deleted' };
    }
    // The full WeChat article can remain visibility:hidden while unrelated
    // resources load. Its DOM text is already available for conversion.
    const text = ((wechatArticle ? root.textContent : root.innerText) || '').trim();
    const title = ((opus && document.querySelector('.opus-module-title__content')?.textContent) ||
      document.querySelector('#activity-name')?.textContent ||
      document.querySelector('meta[property="og:title"]')?.content || document.title || document.querySelector('h1')?.textContent || '').trim();
    const challenge = /安全验证|环境异常|访问受限|访问异常|验证码|人机验证|access denied|just a moment|security check|verify you are human/i;
    const visible = selector => [...document.querySelectorAll(selector)].some(node => node.getClientRects().length);
    const loginPath = /\/(?:i\/flow\/login|login|log-in|signin|sign-in|oauth2?\/authorize|passport\/login)(?:\/|$)/i.test(location.pathname);
    const loginTitle = /^(?:登录|登入|登錄|sign in|log in|login)(?:\s|[-—|/]|$)/i.test(title);
    const loginPrompt = /请先登录|登录后(?:才可|可|继续|查看)|登录以查看|(?:sign|log) in to (?:continue|view|see|read)/i;
    const xLogin = xStatus && !xPost && visible('[data-testid="loginButton"], a[href*="/i/flow/login"], a[href="/login"]');
    const blocked = loginPath || visible('input[type="password"], input[autocomplete="one-time-code"], [role="dialog"] input[autocomplete="username"]') ||
      (!xPost && (loginTitle || challenge.test(title) ||
        (text.length < 2000 && (challenge.test(text.slice(0, 800)) || loginPrompt.test(text))) ||
        xLogin));
    if (blocked) return { state: 'verification', xLogin: !!xLogin };
    if (xStatus && !xPost) return { state: 'waiting' };
    if (!wechatArticle && /该内容已被发布者删除|此内容因违规无法查看|该内容无法查看|此内容已被删除|链接已过期/.test(text) && text.length < 1000) return { error: text.slice(0, 160) };
    // The player and head can both be outside the captured description.
    const metadata = [...document.querySelectorAll([
      'meta[property="og:type"]', 'meta[property="og:description"]', 'meta[name="description"]',
      'meta[name="twitter:description"]', 'meta[property="og:image"]', 'meta[property="og:image:url"]',
      'meta[property="og:image:secure_url"]', 'meta[name="twitter:image"]', 'meta[property="twitter:image"]',
      'meta[name="twitter:image:src"]', 'meta[itemprop="thumbnailUrl"]', 'link[itemprop="thumbnailUrl"]',
      'link[rel="image_src"]', 'script[type="application/ld+json"]', 'video[poster]',
    ].join(','))].map(el => {
      if (el.tagName !== 'VIDEO') return el.outerHTML;
      const poster = document.createElement('meta');
      poster.setAttribute('itemprop', 'thumbnailUrl');
      poster.content = el.poster;
      return poster.outerHTML;
    }).filter(value => value.length < 24_000).slice(0, 16).join('');
    if (!title || (!text && !metadata && !root.querySelector('img,video'))) return { state: 'waiting' };
    // Each native poll advances one viewport. Re-measure after lazy sections
    // appear, stopping at the article boundary even on infinite feeds.
    let incomplete = false;
    const viewport = document.scrollingElement;
    if (viewport && !video && (article || document.querySelector('meta[property="og:type"][content="article" i]') ||
        (single('h1') && root.querySelector('p, pre') && !document.querySelector('article')))) {
      let scroller = root;
      while (scroller && scroller !== viewport) {
        if (scroller.scrollHeight > scroller.clientHeight + 2 && scroller.clientHeight > 0 &&
            /^(auto|scroll)$/.test(getComputedStyle(scroller).overflowY)) break;
        scroller = scroller.parentElement;
      }
      scroller ||= viewport;
      const height = scroller === viewport ? window.innerHeight : scroller.clientHeight;
      const top = scroller === viewport ? 0 : scroller.getBoundingClientRect().top + scroller.clientTop;
      const remaining = Math.min(scroller.scrollHeight - scroller.scrollTop - height,
        scroller === root ? Infinity : root.getBoundingClientRect().bottom - top - height);
      if (height > 0 && remaining > 2) {
        const before = scroller.scrollTop;
        scroller.scrollTo({ top: before + Math.min(remaining, height * 0.85), behavior: 'instant' });
        if (scroller.scrollTop > before) return { state: 'scrolling' };
        incomplete = true;
      }
    }
    const clone = root.cloneNode(true);
    // A responsive image may have only a placeholder in src; currentSrc is
    // the candidate the browser actually selected from picture/srcset.
    const originals = root.querySelectorAll('img');
    clone.querySelectorAll('img').forEach((image, index) => {
      const current = originals[index]?.currentSrc;
      const hasLazySource = ['data-original', 'data-src', 'data-echo', 'data-lazy-src', 'data-actualsrc', '_src'].some(attr => {
        const value = image.getAttribute(attr);
        if (!value?.trim()) return false;
        try { return /^https?:$/.test(new URL(value, document.baseURI).protocol); } catch { return false; }
      });
      if (!hasLazySource && /^https?:/i.test(current || '')) {
        image.setAttribute('src', current);
        image.removeAttribute('srcset');
      }
    });
    // Preserve meaningful CSS-driven typography on otherwise generic nodes.
    // Only differences from the parent are captured; the normal reader theme
    // and semantic element defaults remain in control.
    if (typeof getComputedStyle === 'function') {
      const selector = 'span[class],div[class],p[class],code[class]';
      const sources = root.querySelectorAll(selector);
      const copies = clone.querySelectorAll(selector);
      for (let i = 0; i < sources.length; i++) {
        const original = sources[i];
        const copy = copies[i];
        if (!copy || !original.parentElement) continue;
        const css = getComputedStyle(original);
        const parent = getComputedStyle(original.parentElement);
        if (css.display === 'none') { copy.setAttribute('hidden', ''); continue; }
        for (const prop of ['font-weight', 'font-style', 'text-decoration-line', 'white-space', 'text-align']) {
          const value = css.getPropertyValue(prop);
          if (value && value !== parent.getPropertyValue(prop) && !copy.style.getPropertyValue(prop)) copy.style.setProperty(prop, value);
        }
        if (original.closest('pre,code') && css.color !== parent.color && !copy.style.color) copy.style.color = css.color;
      }
    }
    clone.querySelectorAll('script,style,noscript,template,iframe,object,embed,form,input,button,nav,[hidden],[aria-hidden="true"]').forEach(el => el.remove());
    clone.querySelectorAll('a[href],img').forEach(el => {
      for (const attr of el.tagName === 'IMG' ? ['src', 'data-src', 'data-original', 'data-echo', 'data-lazy-src', 'data-actualsrc', '_src'] : ['href']) {
        const value = el.getAttribute(attr);
        if (value) { try { el.setAttribute(attr, new URL(value, document.baseURI).href); } catch { el.removeAttribute(attr); } }
      }
    });
    // Avoid shipping application state, event handlers and framework attributes.
    // Keep class/id until the desktop can identify page chrome and WeChat code.
    const retained = new Set(['class', 'id', 'style', 'role', 'hidden', 'aria-hidden', 'data-testid',
      'lang', 'dir', 'title', 'href', 'hreflang', 'src', 'srcset', 'alt', 'width', 'height', 'itemprop',
      'data-src', 'data-original', 'data-echo', 'data-lazy-src', 'data-actualsrc', '_src', 'data-lang',
      'colspan', 'rowspan', 'scope', 'headers', 'span', 'start', 'reversed', 'type', 'value',
      'open', 'datetime', 'cite', 'align', 'summary']);
    for (const el of [clone, ...clone.querySelectorAll('*')]) {
      for (const attr of [...(el.attributes || [])]) {
        if (!retained.has(attr.name)) el.removeAttribute(attr.name);
      }
    }
    const html = clone.outerHTML;
    if (html.length > 2 * 1024 * 1024) return { error: '浏览器正文超过 2 MB，请选择更具体的文章页面。' };
    return { title: title.slice(0, 500), html, url: location.href, text: text.slice(0, 6000), metadata, incomplete };
  } catch { return null; }
})()
