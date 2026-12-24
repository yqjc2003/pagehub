/* global pagehubCaptureElement */
(() => {
  globalThis.pagehubClosePicker?.();
  const url = location.href;
  const message = key => chrome.i18n.getMessage(key);
  const controller = new AbortController();
  const listen = (name, fn) => window.addEventListener(name, fn, { capture: true, signal: controller.signal });
  const host = document.createElement('div');
  const shadow = host.attachShadow({ mode: 'closed' });
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`
    :host { all: initial !important; position: fixed !important; inset: 0 !important; z-index: 2147483647 !important; pointer-events: none !important; }
    [hidden] { display: none !important; }
    .box { position: absolute; box-sizing: border-box; background: #22735320; outline: 2px solid #227353; border: 1px solid white; }
    .locked { box-shadow: 0 0 0 200vmax #11271d38; }
    .bar { position: absolute; bottom: 18px; left: 50%; transform: translateX(-50%); display: flex; width: max-content;
      flex-wrap: wrap; max-width: calc(100% - 36px); align-items: center; justify-content: center; gap: 4px;
      padding: 7px; background: #fff; color: #21372d; box-shadow: 0 3px 24px #102c2150; border: 1px solid #c9d8cf;
      border-radius: 10px; font: 14px/1.5 "Microsoft YaHei UI", system-ui, sans-serif; pointer-events: auto; }
    .top { top: 18px; bottom: auto; }
    b { font: bold 18px Georgia, serif; color: #294d3a; padding: 0 10px 0 6px; border-right: 1px solid #dce5df; }
    span { padding: 0 8px; overflow-wrap: anywhere; max-width: min(60vw, 500px); }
    button { font: inherit; border: none; border-radius: 5px; padding: 6px 10px; color: inherit; background: transparent; cursor: pointer; }
    button:hover { background: #e6f0ea; }
    button:disabled { opacity: .42; cursor: default; background: none; }
    button:focus-visible { outline: 2px solid #227353; outline-offset: 1px; }
    .save { background: #295b43; color: white; padding-inline: 18px; }
    .save:hover { background: #17422e; }
    .error { color: #a32a1d; }
  `);
  shadow.adoptedStyleSheets = [sheet];
  function create(parent, tag, text = '') {
    const el = document.createElement(tag);
    el.textContent = text;
    parent.append(el);
    return el;
  }
  const box = create(shadow, 'div');
  box.className = 'box';
  box.hidden = true;
  const bar = create(shadow, 'div');
  bar.className = 'bar';
  bar.setAttribute('role', 'toolbar');
  bar.setAttribute('aria-label', message('captureElementMenu'));
  create(bar, 'b', 'PageHub');
  const label = create(bar, 'span');
  label.setAttribute('role', 'status');
  function button(key, action) {
    const el = create(bar, 'button', message(key));
    el.type = 'button';
    el.addEventListener('click', event => { if (event.isTrusted) action(); });
    return el;
  }
  const expand = button('pickerExpand', () => resize(true));
  const shrink = button('pickerShrink', () => resize(false));
  const reset = button('pickerReset', () => select(null, false));
  const cancel = button('pickerCancel', close);
  const save = button('pickerSave', confirm);
  save.className = 'save';
  document.documentElement.append(host);
  let target;
  let locked = false;
  let finished = false;
  let timer;
  const children = [];

  function close() {
    controller.abort();
    clearTimeout(timer);
    host.remove();
    if (globalThis.pagehubClosePicker === close) delete globalThis.pagehubClosePicker;
  }
  globalThis.pagehubClosePicker = close;
  function eligible(el) {
    return el && el !== host && el !== document.body && el !== document.documentElement && el.isConnected;
  }
  function draw() {
    box.hidden = !eligible(target);
    if (box.hidden) return;
    const rect = target.getBoundingClientRect();
    Object.assign(box.style, {
      top: rect.top + 'px', left: rect.left + 'px', width: rect.width + 'px', height: rect.height + 'px',
    });
    if (!locked) bar.classList.toggle('top', rect.top > innerHeight / 2 && rect.bottom > innerHeight - 100);
  }
  function select(el, pin) {
    target = eligible(el) ? el : null;
    locked = pin && !!target;
    children.length = 0;
    for (const control of [expand, shrink, reset, save]) control.hidden = !locked;
    box.classList.toggle('locked', locked);
    update();
  }
  function update() {
    label.className = '';
    label.textContent = locked ? '<' + target.localName + '>' : message('pickerHint');
    expand.disabled = !eligible(target?.parentElement);
    shrink.disabled = !children.length;
    draw();
  }
  function resize(larger) {
    if (!locked) return;
    if (larger && eligible(target.parentElement)) {
      children.push(target);
      target = target.parentElement;
    } else if (!larger && children.length) {
      target = children.pop();
    }
    update();
  }
  function error(title) {
    label.textContent = title;
    label.className = 'error';
  }
  async function confirm() {
    if (finished || !locked) return;
    if (url !== location.href) return error(message('urlChanged'));
    if (!eligible(target)) return error(message('pageChanged'));
    let data;
    try { data = pagehubCaptureElement(target); }
    catch { return error(message('failed')); }
    if (!data) return error(message('pickerEmpty'));

    finished = true;
    controller.abort();
    box.hidden = true;
    for (const control of [expand, shrink, reset, cancel, save]) control.hidden = true;
    label.className = '';
    label.textContent = message('capturing');
    try {
      const result = await (globalThis.browser ?? chrome).runtime.sendMessage({ type: 'capture-element', url, ...data });
      if (result?.ok) label.textContent = result.title;
      else error(result?.title || message('failed'));
    } catch { error(message('unavailable')); }
    if (host.isConnected) timer = setTimeout(close, 4000);
  }

  select(null, false);
  listen('pagehide', close);
  listen('resize', draw);
  listen('scroll', draw);
  listen('pointermove', event => {
    if (!locked && event.isTrusted && event.target !== host && event.target !== target) select(event.target, false);
  });
  // Swallow the whole click sequence, including clicks on links and buttons.
  for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'auxclick']) {
    listen(type, event => {
      if (event.target === host || !event.isTrusted) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      if (type === 'click' && event.button === 0) select(event.target, true);
    });
  }
  listen('keydown', event => {
    if (!event.isTrusted || event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.key !== 'Escape' && (!locked || !['ArrowUp', 'ArrowDown', 'Enter'].includes(event.key))) return;
    if (event.key === 'Enter' && event.target === host) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (event.key === 'Escape') close();
    else if (event.key === 'Enter') confirm();
    else resize(event.key === 'ArrowUp');
  });
})();
