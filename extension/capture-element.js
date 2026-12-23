// Loaded in the extension's isolated world only for “收录指定元素”.
function pagehubCaptureElement(root) {
  // Rebuild in an inert document. Never attach copied nodes to the live page,
  // trigger its custom elements, or send event handlers and form data.
  const doc = document.implementation.createHTMLDocument('');
  const skip = 'script,style,link,meta,noscript,template,iframe,object,embed,form,input,button,select,textarea,video,audio,canvas,svg,source,[hidden],[aria-hidden="true"],[contenteditable]:not([contenteditable="false"]),.code-snippet__line-index';
  const blocks = 'article,aside,blockquote,div,dl,figure,footer,h1,h2,h3,h4,h5,h6,header,hr,main,nav,ol,p,pre,section,table,ul';
  const typography = ['color', 'font-family', 'font-size', 'font-weight', 'font-style', 'line-height', 'text-align', 'letter-spacing', 'white-space'];
  const blank = /^[\s\u200b\ufeff]*$/;
  const lazy = ['data-original', 'data-src', 'data-echo', 'data-lazy-src', 'data-actualsrc', '_src'];

  function webUrl(value) {
    if (!value?.trim()) return null;
    try {
      const url = new URL(value, document.baseURI);
      if (/^https?:$/.test(url.protocol)) return url.href;
    } catch { /* Omit invalid links and try other image candidates. */ }
    return null;
  }

  function appearance(node, style, parent) {
    const properties = [];
    const add = (name, value) => properties.push(name + ':' + value);
    // Inherited values only need to be written once per change. Reader defaults
    // for headings, quotes, code and links can otherwise override inheritance.
    const reset = node.matches('h1,h2,h3,h4,h5,h6,pre,blockquote');
    for (const key of typography) {
      const value = style.getPropertyValue(key);
      const overridden = (key === 'color' && node.matches('a')) ||
        (key === 'font-family' && node.matches('code')) || (key === 'text-align' && node.matches('td,th'));
      if (value && (reset || overridden || !parent || value !== parent.getPropertyValue(key))) add(key, value);
    }
    if (style.textDecorationLine !== 'none' || node.matches('a')) add('text-decoration-line', style.textDecorationLine);
    if (style.textIndent !== '0px' && style.textIndent !== parent?.textIndent) add('text-indent', style.textIndent);
    if (style.display === 'flex' || style.display === 'inline-flex') {
      add('display', style.display);
      add('flex-direction', style.flexDirection);
      add('flex-wrap', 'wrap');
      add('gap', style.gap);
    } else if (style.display === 'inline-block' || (style.display === 'block' && node.matches('span,a,img,code'))) {
      add('display', style.display);
    }
    if (style.borderRadius !== '0px') add('border-radius', style.borderRadius);
    for (const side of ['top', 'right', 'bottom', 'left']) {
      for (const key of ['padding-', 'margin-']) {
        const value = style.getPropertyValue(key + side);
        // Centered containers often have enormous computed outer margins.
        if (key === 'margin-' && !parent) continue;
        const hasDefault = key === 'padding-' ? node.matches('blockquote,pre,td,th') :
          node.matches('blockquote,figure,ol,ul') || (['top', 'bottom'].includes(side) && node.matches('p,pre,h1,h2,h3,h4,h5,h6'));
        if (value !== '0px' || hasDefault) add(key + side, value);
      }
      const border = 'border-' + side;
      if (style.getPropertyValue(border + '-width') !== '0px') add(border, style.getPropertyValue(border));
    }
    return properties.join(';');
  }

  function tidy(el, inline) {
    // Keep a single blank line between runs of text. Whitespace and invisible
    // placeholders between breaks must not restart the count.
    let breaks = inline ? 0 : 2;
    for (const child of [...el.childNodes]) {
      if (child.nodeName === 'BR') {
        if (++breaks > 2) child.remove();
      } else if (child.nodeType === Node.TEXT_NODE && blank.test(child.data)) {
        if (breaks || child.nextSibling?.nodeName === 'BR') child.remove();
      } else {
        breaks = 0;
      }
    }
    if (!inline) while (el.lastChild?.nodeName === 'BR') el.lastChild.remove();
  }

  function copy(node, parent, verbatim) {
    if (node.nodeType === Node.TEXT_NODE) {
      const text = verbatim ? node.data : node.data.replace(/\r?\n(?:[ \t]*\r?\n){2,}/g, '\n\n');
      return doc.createTextNode(text);
    }
    if (node.nodeType !== Node.ELEMENT_NODE || node.matches(skip)) return null;
    const style = getComputedStyle(node);
    if (style.display === 'none' || style.visibility !== 'visible' || style.opacity === '0') return null;
    const tag = node.localName;
    const el = doc.createElement(tag.includes('-') ? (style.display === 'inline' ? 'span' : 'div') : tag);
    if (tag === 'br' || tag === 'wbr') return el;
    for (const key of ['alt', 'title', 'lang', 'dir', 'colspan', 'rowspan', 'start', 'open']) {
      if (node.hasAttribute(key)) el.setAttribute(key, node.getAttribute(key));
    }
    if (tag === 'img') {
      const src = [...lazy.map(key => node.getAttribute(key)), node.currentSrc, node.getAttribute('src')].map(webUrl).find(Boolean);
      if (!src) return el.alt ? doc.createTextNode(el.alt) : null;
      el.setAttribute('src', src);
      if (node.width > 0) el.setAttribute('width', node.width);
    }
    if (tag === 'a') {
      const href = webUrl(node.getAttribute('href'));
      if (href) el.setAttribute('href', href);
    }
    if (node.matches('pre.code-snippet__js')) el.className = 'code-snippet__js';
    const preserve = verbatim || node.matches('pre,code,kbd,samp') || ['pre', 'pre-wrap', 'break-spaces'].includes(style.whiteSpace);
    for (const child of node.childNodes) {
      const result = copy(child, style, preserve);
      if (result) el.append(result);
    }
    if (!preserve) {
      const inline = style.display === 'inline';
      tidy(el, inline);
      if (el.matches('div,section,p,span,article,aside') && blank.test(el.textContent) && !el.querySelector('img,hr,table,br')) {
        return inline && el.textContent ? doc.createTextNode(' ') : null;
      }
    }
    const css = appearance(node, style, parent);
    if (css) el.setAttribute('style', css);
    // Keep block boundaries around loose text but unwrap redundant containers.
    if (!preserve && !el.attributes.length && (el.matches('span') ||
      (el.matches('div') && [...el.childNodes].every(child => child.matches?.(blocks) || (child.nodeType === Node.TEXT_NODE && blank.test(child.data)))))) {
      const fragment = doc.createDocumentFragment();
      while (el.firstChild) fragment.append(el.firstChild);
      return fragment;
    }
    return el;
  }

  if (root.closest(skip)) return null;
  const content = copy(root, null, false);
  if (!content || (blank.test(content.textContent) && !content.matches?.('img') && !content.querySelector?.('img'))) return null;
  // Restore the parsing context required by a standalone cell, row or list item.
  let container = content;
  const wrappers = { td: ['tr', 'tbody', 'table'], th: ['tr', 'thead', 'table'], tr: ['tbody', 'table'],
    tbody: ['table'], thead: ['table'], tfoot: ['table'], caption: ['table'], li: [root.parentElement?.localName === 'ol' ? 'ol' : 'ul'] };
  for (const name of wrappers[root.localName] || []) {
    const parent = doc.createElement(name);
    parent.append(container);
    container = parent;
  }
  doc.body.append(container);
  const heading = doc.querySelector('h1,h2,h3,h4,h5,h6')?.textContent.trim();
  const title = (heading || document.title.trim() || doc.body.textContent.trim() || location.hostname).slice(0, 500);
  return { title, html: doc.body.innerHTML };
}
