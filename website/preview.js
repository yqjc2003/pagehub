const articles = [
  {
    title: '人工智能革命',
    date: '2015.01.22',
    path: '2015/01/artificial-intelligence-revolution-1.html',
    tag: '人工智能',
    summary: '为什么我们总低估未来的变化？',
    body: '想象把一位生活在两百年前的人带到今天。飞机、手机和互联网，哪一样最让他吃惊？',
    detail: '蒂姆·厄本用这场时间旅行解释技术进步为何会加速，继而探讨从专用人工智能走向通用智能的可能路径。',
    note: '下次做长期预测时，先回头看看过去十年的变化速度。'
  },
  {
    title: '为什么会拖延',
    date: '2013.10.30',
    path: '2013/10/why-procrastinators-procrastinate.html',
    tag: '心理学',
    summary: '明明知道该做什么，却迟迟不开始。',
    body: '准备写报告时，你决定先看一段视频。再抬头，整个下午已经过去了。',
    detail: '作者把追求即时快乐的冲动比作一只抢走方向盘的猴子。直到截止日期临近，恐慌才把它吓跑。可那些没有期限的计划怎么办？',
    note: '给搁置的读书计划约个时间，周五和朋友聊第一章。'
  },
  {
    title: '费米悖论',
    date: '2014.05.21',
    path: '2014/05/fermi-paradox.html',
    tag: '天文学',
    summary: '星星这么多，为什么宇宙如此安静？',
    body: '银河系里有数千亿颗恒星。即使只有极少数行星孕育了文明，我们也有理由期待看到它们留下的踪迹。',
    detail: '文章梳理了几种解释。也许生命演化要跨过一道极难的门槛，也许我们还不知道该寻找什么信号。',
    note: '如果演化真有一道难关，人类已经跨过去了吗？'
  }
];

const entries = document.querySelector('.entries');
const reading = document.querySelector('.reading');
const search = document.querySelector('.app-search input');
const listCount = document.querySelector('.list-count');
const emptyList = document.querySelector('.empty-list');
const emptyReader = document.querySelector('.reader-empty');
const views = document.querySelector('.views');
const viewButtons = Array.from(views.querySelectorAll('button[data-view]'));

let currentArticle = articles[0];

function selectArticle(article, selected) {
  currentArticle = article;
  for (const button of entries.children) {
    button.setAttribute('aria-pressed', String(button === selected));
  }
  reading.querySelector('h2').textContent = article.title;
  const link = reading.querySelector('a');
  link.href = 'https://waitbutwhy.com/' + article.path;
  reading.querySelector('time').textContent = article.date;
  reading.querySelector('.demo-summary p').textContent = article.summary;
  document.querySelector('#article').replaceChildren(...[article.body, article.detail].map(text => {
    const paragraph = document.createElement('p');
    paragraph.textContent = text;
    return paragraph;
  }));
  document.querySelector('#notes .note-text').textContent = article.note;
  document.querySelector('#saved').textContent = '标签 · ' + article.tag + '　来源 · Wait But Why';
  reading.scrollTop = 0;
}

function renderEntries(query = '') {
  const terms = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  const matching = articles.filter(article => {
    const haystack = [article.title, article.tag, article.summary, article.body, article.detail, 'Wait But Why'].join(' ').toLocaleLowerCase();
    return terms.every(term => haystack.includes(term));
  });
  const selection = matching.includes(currentArticle) ? currentArticle : matching[0];
  const rows = matching.map(article => {
    const button = document.createElement('button');
    button.type = 'button';
    const title = document.createElement('strong');
    title.textContent = article.title;
    const metadata = document.createElement('small');
    metadata.textContent = 'Wait But Why · ' + article.date;
    const summary = document.createElement('span');
    summary.textContent = article.summary;
    const footer = document.createElement('span');
    footer.className = 'entry-footer';
    const tag = document.createElement('small');
    tag.textContent = article.tag;
    footer.append(tag, article === articles[1] ? '↗　♥　⋯' : '↗　♡　⋯');
    button.append(title, metadata, summary, footer);
    button.setAttribute('aria-pressed', String(article === selection));
    button.addEventListener('click', () => selectArticle(article, button));
    return button;
  });
  entries.replaceChildren(...rows);
  listCount.textContent = matching.length + ' 条';
  emptyList.hidden = matching.length !== 0;
  if (selection) selectArticle(selection, rows[matching.indexOf(selection)]);
  reading.hidden = !selection;
  emptyReader.hidden = Boolean(selection);
  views.hidden = !selection;
  for (const button of viewButtons) button.disabled = !selection;
}

search.addEventListener('input', () => renderEntries(search.value));
renderEntries();

views.addEventListener('click', (event) => {
  const selected = event.target.closest('button[data-view]');
  if (!selected) return;
  const target = selected.getAttribute('aria-pressed') === 'true' ? 'article' : selected.dataset.view;
  reading.scrollTop = 0;
  for (const button of viewButtons) {
    const active = button.dataset.view === target;
    button.setAttribute('aria-pressed', String(active));
    document.getElementById(button.dataset.view).hidden = !active;
  }
});
