import { readInspiration, writeInspiration } from './inspiration.mjs';
import { decodeBodySource, detectBodyFormat, encodeBodySource, htmlPrefix } from './html-source.mjs';
import { toggleTag } from './library-filter.mjs';

const linkHint = '按 Enter 解析网页，也可以手动填写标题后保存链接。';
const contentHints = {
  website: '网站只保存链接和简介。',
  repo: '代码仓库会根据公开资料生成简介。',
  github_repo: '代码仓库会保存可读取的 README 和简介。',
  profile: '网站简介会根据 GitHub 公开资料生成。',
  video: '视频会保存简介和观看链接，并尝试获取封面。',
};

function parsedTags(value) {
  return value.split(/[,，]/).map(tag => tag.trim()).filter(Boolean);
}

function snapshot(form) {
  return JSON.stringify([...new FormData(form)]);
}

// The editor groups sources that still need different capture and reader modes.
export function bookmarkType(kind) {
  if (kind === 'profile') return 'website';
  if (kind === 'github_repo' || kind === 'project_readme') return 'repo';
  return kind;
}

export function isLinkOnlyType(kind) {
  return ['website', 'repo', 'profile', 'video'].includes(kind);
}

export async function saveEditorContent(invoke, mode, values, context, result) {
  const { item, data, note, anchor, clip, marker } = context;
  const tags = parsedTags(values.tags);
  if (mode === 'note') {
    const params = { itemId: item.id, body: values.body, tags };
    if (note) return invoke('edit_reader_note', { ...params, id: note.id });
    if (anchor) return invoke('add_annotation', { ...params, anchor });
    return invoke('add_reader_note', params);
  }
  if (mode === 'link' && !item) {
    let body = result?.body || '';
    if (body.startsWith(htmlPrefix) && values.webFormat === 'md') {
      body = await invoke('convert_to_markdown', { body, url: values.url });
    }
    return invoke('save_item', {
      item: {
        url: values.url, title: values.title, summary: values.summary, tags, body,
        source_note: result?.warning || '', images: result?.images || [],
        source_incomplete: !!result?.source_incomplete, content_type: result?.content_type || null,
      },
    });
  }
  let content = { title: values.title, summary: values.summary, body: null };
  if (mode === 'clip') {
    content = writeInspiration(values.body, clip?.source);
    if (clip?.source) content.title = data.title;
    if (clip && values.body === clip.text) content = { title: data.title, summary: data.summary, body: null };
  } else if (mode === 'article') {
    content.body = encodeBodySource(values.body, values.format ?? detectBodyFormat(values.body), marker);
  } else if (mode === 'link' && values.contentType && values.contentType !== bookmarkType(item.content_type)) {
    content.content_type = values.contentType;
  }
  if (item) return invoke('edit_item', { item: { id: item.id, ...content, tags } });
  return invoke('create_note_article', { note: { ...content, tags } });
}

export function initContentEditor({ invoke, getItems, onSaved }) {
  const dialog = document.querySelector('#add-dialog');
  const heading = dialog.querySelector('h2');
  const body = dialog.querySelector('.editor-body');
  const modes = dialog.querySelector('.segmented');
  const save = dialog.querySelector('#save-add');
  const message = dialog.querySelector('#message');
  const forms = Object.fromEntries([...dialog.querySelectorAll('form')].map(form => [form.dataset.mode, form]));
  const link = forms.link.elements;
  const analyze = dialog.querySelector('#analyze');
  const hint = dialog.querySelector('#content-kind-hint');
  const webFormat = dialog.querySelector('#web-format-field');
  const typeField = dialog.querySelector('#content-type-field');
  const typeHint = dialog.querySelector('#content-type-hint');
  const source = dialog.querySelector('#clip-attribution');
  const sourceLink = source.querySelector('a');
  const quote = dialog.querySelector('#annotation-quote');
  const articleAI = dialog.querySelector('#analyze-article');
  const article = forms.article.elements;
  let draftRequest;
  function resetDraftRequest() {
    draftRequest = null;
    articleAI.disabled = false;
    articleAI.textContent = 'AI 识别';
  }
  articleAI.addEventListener('click', async () => {
    if (saving || draftRequest) return;
    message.classList.remove('error');
    if (!article.body.value.trim()) {
      message.textContent = '请先填写正文。';
      article.body.focus();
      return;
    }
    const request = draftRequest = { snapshot: snapshot(forms.article) };
    articleAI.disabled = save.disabled = true;
    articleAI.textContent = '识别中…';
    message.textContent = '';
    try {
      const source = article.body.value;
      const result = await invoke('analyze_article_draft', {
        title: article.title.value.trim(),
        body: encodeBodySource(source, detectBodyFormat(source)),
      });
      if (draftRequest !== request) return;
      if (request.snapshot !== snapshot(forms.article)) {
        message.textContent = '草稿已修改，请重新识别。';
        return;
      }
      article.summary.value = result.summary;
      const selected = parsedTags(article.tags.value);
      for (const tag of result.tags) {
        if (!selected.some(value => value.toLowerCase() === tag.toLowerCase())) selected.push(tag);
      }
      article.tags.value = selected.join(', ');
      renderTags(forms.article);
    } catch (error) {
      if (draftRequest !== request) return;
      message.textContent = String(error);
      message.classList.add('error');
    } finally {
      if (draftRequest === request) {
        resetDraftRequest();
        save.disabled = false;
      }
    }
  });
  const initial = new Map();
  let tags = [];
  let active;
  let context;
  let saving = false;
  let analysis;
  let classificationTimer;

  function renderTags(form) {
    const input = form.elements.tags;
    const choices = form.querySelector('.tag-choices');
    const selected = parsedTags(input.value);
    const selectedKeys = new Set(selected.map(tag => tag.toLowerCase()));
    const options = new Map(tags.map(tag => [tag.toLowerCase(), tag]));
    for (const tag of selected) {
      if (!options.has(tag.toLowerCase())) options.set(tag.toLowerCase(), tag);
    }
    const buttons = [];
    for (const [key, tag] of options) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = tag;
      button.setAttribute('aria-pressed', String(selectedKeys.has(key)));
      buttons.push(button);
    }
    const focused = choices.contains(document.activeElement) ? document.activeElement.textContent : null;
    choices.replaceChildren(...buttons);
    if (focused) (buttons.find(button => button.textContent === focused) || input).focus({ preventScroll: true });
  }

  for (const form of Object.values(forms)) {
    const field = document.querySelector('#editor-tags').content.cloneNode(true);
    form.append(field);
    const input = form.elements.tags;
    input.addEventListener('input', () => renderTags(form));
    form.querySelector('.tag-choices').addEventListener('click', event => {
      const button = event.target.closest('button');
      if (!button) return;
      input.value = toggleTag(parsedTags(input.value), button.textContent).join(', ');
      renderTags(form);
    });
    form.addEventListener('submit', submit);
  }

  function showMode(mode) {
    if (mode !== 'article') resetDraftRequest();
    active = forms[mode];
    for (const form of Object.values(forms)) form.hidden = form !== active;
    for (const button of modes.children) {
      button.setAttribute('aria-pressed', String(button.dataset.addMode === mode));
    }
    const editing = !!context.note || (mode !== 'note' && !!context.item);
    const names = { link: '收藏', article: '文章', clip: '灵感', note: '笔记' };
    heading.textContent = editing ? '编辑' + names[mode] : mode === 'note' ? '新增笔记' : '新增内容';
    save.textContent = editing ? '保存修改' : '保存' + names[mode];
    save.setAttribute('form', active.id);
    save.disabled = mode === 'link' ? analysis.loading : !!draftRequest;
    message.textContent = mode === 'link' ? analysis.status : '';
    message.classList.toggle('error', mode === 'link' && !!analysis.error);
    renderTags(active);
    if (!dialog.open) dialog.showModal();
    body.scrollTop = 0;
    const input = mode === 'link' && !editing ? link.url : active.elements.namedItem('title') || active.elements.body;
    input.focus({ preventScroll: true });
  }

  function showTypeHint() {
    const kind = link.contentType.value;
    if (kind === 'repo') {
      typeHint.textContent = '显示已保存的正文或仓库简介。切换类型不会重新获取 README。';
      return;
    }
    typeHint.textContent = isLinkOnlyType(kind)
      ? '显示简介和原网页链接，已保存的正文会保留。'
      : '显示已保存的正文。切换类型不会重新获取网页。';
  }
  link.contentType.addEventListener('change', showTypeHint);

  function open(mode, { item = null, data = null, note = null, anchor = null, defaults = [] } = {}) {
    if (dialog.open || saving) return;
    context = { item, data, note, anchor };
    for (const form of Object.values(forms)) {
      form.reset();
      form.elements.tags.value = defaults.join(', ');
      form.querySelector('.tag-choices').scrollTop = 0;
    }
    modes.hidden = !!item;
    article.format.hidden = article.format.disabled = !item;
    articleAI.hidden = !!item;
    link.url.disabled = dialog.querySelector('#link-fields').hidden = !!item;
    typeField.hidden = link.contentType.disabled = mode !== 'link' || !item;
    if (!typeField.hidden) {
      link.contentType.value = bookmarkType(item.content_type);
      showTypeHint();
    }
    link.title.placeholder = item ? '标题' : '解析网页或手动填写标题';
    source.hidden = true;
    resetAnalysis();
    if (mode === 'note') {
      const text = note?.anchor_text || anchor?.text || '';
      const title = dialog.querySelector('#annotation-source');
      title.textContent = title.title = item.title;
      quote.hidden = !text;
      quote.textContent = text;
      const input = forms.note.elements.body;
      input.value = note?.body || '';
      input.required = !text;
      input.placeholder = text ? '写下想法，留空则只收藏选中内容' : '写下你对这篇内容的想法…';
    } else if (item && mode === 'clip') {
      if (!data.inspiration) throw new Error('灵感已更改，请刷新后重试');
      context.clip = readInspiration(data.body);
      forms.clip.elements.body.value = context.clip.text;
      if (context.clip.source) {
        source.hidden = false;
        sourceLink.href = sourceLink.title = data.inspiration.url;
        sourceLink.textContent = data.title;
      }
    } else if (item) {
      const fields = forms[mode].elements;
      fields.title.value = item.title;
      fields.summary.value = item.summary;
      if (mode === 'article') {
        const { format, source, marker } = decodeBodySource(data.body);
        fields.format.value = format;
        fields.body.value = source;
        context.marker = marker;
      }
    }
    initial.clear();
    for (const form of Object.values(forms)) initial.set(form, snapshot(form));
    showMode(mode);
  }

  function dirty(form) {
    return initial.get(form) !== snapshot(form);
  }
  function hasChanges() {
    return dialog.open && Object.values(forms).some(dirty);
  }
  function close() {
    clearTimeout(classificationTimer);
    resetDraftRequest();
    analysis = null;
    context = null;
    dialog.close();
  }
  function cancel() {
    if (saving) return;
    if (!hasChanges() || window.confirm('放弃本次未保存的内容？')) close();
  }
  dialog.addEventListener('cancel', event => { event.preventDefault(); cancel(); });
  dialog.querySelector('#close-add').addEventListener('click', cancel);
  dialog.querySelector('#cancel-add').addEventListener('click', cancel);
  modes.addEventListener('click', event => {
    const mode = event.target.dataset.addMode;
    if (mode && !saving) showMode(mode);
  });
  dialog.addEventListener('keydown', event => {
    if (event.isComposing || event.key !== 'Enter') return;
    if (event.ctrlKey || event.metaKey) {
      event.preventDefault();
      if (!save.disabled) active.requestSubmit();
    } else if (event.target === link.url) {
      event.preventDefault();
      analyzeUrl();
    }
  });
  sourceLink.addEventListener('click', async event => {
    event.preventDefault();
    try { await invoke('open_original', { url: sourceLink.href }); }
    catch (error) { message.textContent = String(error); }
  });

  // Only the current URL's request may fill fields, even after reopening the dialog.
  function resetAnalysis() {
    clearTimeout(classificationTimer);
    analysis = { status: '', loading: false, generated: {} };
    hint.textContent = linkHint;
    webFormat.hidden = true;
    link.webFormat.value = 'html';
    analyze.disabled = save.disabled = false;
    message.textContent = '';
    message.classList.remove('error');
  }

  function checkUrl() {
    if (!link.url.reportValidity()) return false;
    const url = new URL(link.url.value.trim());
    if (!['http:', 'https:'].includes(url.protocol)) throw new Error('仅支持 HTTP 或 HTTPS 网址');
    if (getItems().some(item => item.url === url.href)) throw new Error('该链接已收录，请在列表中打开已有收藏。');
    return true;
  }

  link.url.addEventListener('input', () => {
    for (const [key, value] of Object.entries(analysis.generated)) {
      if (link[key].value === value) link[key].value = '';
    }
    resetAnalysis();
    renderTags(forms.link);
    const request = analysis;
    const url = link.url.value.trim();
    if (!url || !link.url.validity.valid) return;
    classificationTimer = setTimeout(async () => {
      try {
        const kind = await invoke('classify_url', { url });
        if (request === analysis) hint.textContent = contentHints[kind] || linkHint;
      } catch {
        if (request === analysis) hint.textContent = '请输入有效的 HTTP 或 HTTPS 网址。';
      }
    }, 150);
  });

  async function analyzeUrl() {
    if (analyze.disabled || saving) return;
    const request = { ...analysis, error: false };
    analysis = request;
    clearTimeout(classificationTimer);
    try {
      if (!checkUrl()) return;
      message.classList.remove('error');
      request.loading = true;
      analyze.disabled = save.disabled = true;
      request.status = message.textContent = '正在读取网页，如需登录请在收录窗口完成。';
      const result = await invoke('analyze_url', { url: link.url.value.trim() });
      if (analysis !== request) return;
      request.result = result;
      for (const [key, value] of Object.entries({ title: result.title, summary: result.summary, tags: result.tags.join(', ') })) {
        if (!link[key].value.trim() || link[key].value === request.generated[key]) {
          link[key].value = value;
          request.generated[key] = link[key].value;
        }
      }
      renderTags(forms.link);
      webFormat.hidden = !result.body.startsWith(htmlPrefix);
      hint.textContent = result.body.trim() ? '已获取正文，保存时将一并收录。' : contentHints[result.content_type] || '未获取正文，可保存链接和摘要。';
      request.status = result.warning || '解析完成，请检查后保存。';
    } catch (error) {
      request.error = true;
      request.status = String(error);
    } finally {
      if (analysis === request) {
        request.loading = analyze.disabled = false;
        if (active === forms.link) {
          save.disabled = false;
          message.textContent = request.status;
          message.classList.toggle('error', request.error);
        }
      }
    }
  }
  analyze.addEventListener('click', analyzeUrl);

  async function submit(event) {
    event.preventDefault();
    if (saving || save.disabled || event.target !== active) return;
    const mode = active.dataset.mode;
    const saved = { mode, tags: parsedTags(active.elements.tags.value), item: context.item, note: context.note };
    try {
      if (mode === 'link' && !context.item && !checkUrl()) return;
      const values = Object.fromEntries(new FormData(active));
      if (active.elements.body?.required && !values.body.trim()) {
        active.elements.body.focus();
        throw new Error(mode === 'note' ? '请填写笔记内容' : '请写下灵感内容');
      }
      saving = save.disabled = body.inert = true;
      message.textContent = '正在保存…';
      message.classList.remove('error');
      const id = await saveEditorContent(invoke, mode, values, context, analysis.result);
      if (mode === 'note') saved.noteId = context.note?.id ?? id;
    } catch (error) {
      message.textContent = String(error);
      message.classList.add('error');
      return;
    } finally {
      saving = save.disabled = body.inert = false;
    }
    // Saving one tab must never discard a draft in another.
    const remaining = Object.values(forms).find(form => form !== active && dirty(form));
    if (remaining) {
      active.reset();
      if (active === forms.link) {
        resetAnalysis();
      }
      initial.set(active, snapshot(active));
      showMode(remaining.dataset.mode);
      message.textContent = '已保存，可继续编辑这份草稿。';
    } else close();
    await onSaved(saved);
  }

  return {
    create: (mode, defaults) => open(mode, { defaults }),
    edit: (item, data) => open(item.inspiration ? 'clip' : item.content_type === 'note' ? 'article' : 'link', { item, data, defaults: item.tags }),
    note: (item, note = null, anchor = null) => open('note', { item, note, anchor, defaults: note?.tags ?? item.tags }),
    setTags(next) {
      tags = next;
      if (dialog.open) renderTags(active);
    },
    hasChanges,
  };
}
