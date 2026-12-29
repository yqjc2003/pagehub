import { copyFileSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { join, resolve, sep } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const target = realpathSync(resolve('src-tauri/target'));
const dir = realpathSync(mkdtempSync(join(target, 'native-smoke-')));
if (!dir.toLowerCase().startsWith(`${target.toLowerCase()}${sep}`)) throw Error('测试目录越界');
try {
  const exe = join(dir, 'pagehub-native.exe');
  copyFileSync(process.env.PAGEHUB_SMOKE_BINARY || join(target, 'release/pagehub-desktop.exe'), exe);
  const url = 'https://example.com/native-capture';
  const page = { url, title: '本机收录测试', html: '<article data-app="junk"><div class="wrap"><div><h1><span>本机收录测试</span></h1><p><span><span>这是来自浏览器的独立收录正文。</span></span><strong>加粗</strong></p><p style="text-align:center;position:fixed">居中</p><table><tr><td colspan="2">表格</td></tr></table><pre><code>let x = 1;\n  x++;</code></pre><div class="share-buttons">分享干扰</div></div></div></article>', text: '这是来自浏览器的独立收录正文。', metadata: '' };
  async function send(message, onReceipt) {
    const body = Buffer.from(JSON.stringify(message));
    const header = Buffer.alloc(4); header.writeUInt32LE(body.length);
    const child = spawn(exe, [], { windowsHide: true, env: { ...process.env, PAGEHUB_DATA_DIR: dir }, stdio: ['pipe', 'pipe', 'pipe'] });
    const chunks = []; const errors = [];
    child.stdout.on('data', b => {
      chunks.push(b);
      const output = Buffer.concat(chunks);
      if (output.length >= 4 && output.readUInt32LE(0) === output.length - 4) {
        onReceipt?.(JSON.parse(output.subarray(4).toString()), child);
      }
    });
    child.stderr.on('data', b => errors.push(b));
    child.stdin.end(Buffer.concat([header, body]));
    const code = await new Promise((resolvePromise, reject) => {
      const timer = setTimeout(() => { child.kill(); reject(Error('本机收录超时')); }, 45000);
      child.on('error', reject); child.on('close', c => { clearTimeout(timer); resolvePromise(c); });
    });
    const output = Buffer.concat(chunks);
    if (output.length < 4 || output.readUInt32LE(0) !== output.length - 4) throw Error(`响应格式错误：${code} ${Buffer.concat(errors)}`);
    return JSON.parse(output.subarray(4).toString());
  }
  const first = await send({ url, page });
  if (!first.ok || first.data.status !== 'created') throw Error(`收录失败：${JSON.stringify(first)}`);
  const second = await send({ url, page });
  if (!second.ok || second.data.status !== 'exists') throw Error('重复保护失败');
  const selectedUrl = 'https://example.com/';
  const selected = {
    url: selectedUrl, title: '选中片段', selectedElement: true, text: '', metadata: '',
    html: '<section style="color:rgb(41, 77, 58);position:fixed"><p>一个段落</p></section>',
  };
  const clip = await send({ url: selectedUrl, page: selected });
  if (!clip.ok || clip.data.status !== 'created') throw Error(`选区收录失败：${JSON.stringify(clip)}`);
  const duplicate = await send({ url, page: { ...selected, url } });
  if (duplicate.data?.status !== 'exists') throw Error('选区不得覆盖同网址的原收藏');
  const one = await send({kind: 'inspiration', url, title: '来源页面', selection: '第一条 <script>文字</script>\n第二行'});
  const two = await send({kind: 'inspiration', url, title: '来源页面', selection: '同网址另一条选中文字'});
  if (!one.ok || !two.ok) throw Error('文字灵感收录失败：'+JSON.stringify([one,two]));
  const blank = await send({kind: 'inspiration', url, title: '空', selection: ' '});
  if (blank.ok) throw Error('不应收录空灵感');
  const invalid = await send({ url: 'file:///test' });
  if (invalid.ok) throw Error('应拒绝非 HTTP 网址');
  const db = new DatabaseSync(join(dir, 'pagehub.sqlite3'), { readOnly: true });
  const item = db.prepare('SELECT title, body, content_type FROM items WHERE url = ?');
  const row = item.get(url);
  const saved = item.get(selectedUrl);
  const inspirations = db.prepare("SELECT url,title,body,tags FROM items WHERE content_type='note' ORDER BY created_at, id").all();
  db.close();
  const journal = new DatabaseSync(join(dir, 'sync-local.db'), { readOnly: true });
  const pending = journal.prepare("SELECT count(DISTINCT entity_id) AS items, count(DISTINCT device_id) AS devices FROM sync_changes WHERE entity_type='article' AND operation='create'").get();
  const cursors = journal.prepare("SELECT location_id, sequence, snapshot_ms FROM sync_cursors").all();
  journal.close();
  if (pending.items !== 4 || pending.devices !== 1 || cursors.length) throw Error('独立收录变更或同步游标不正确');
  if (inspirations.length !== 2 || inspirations.some(note => note.url !== null || note.title !== '来源页面' || !note.body.includes(url) || note.tags !== '[]')) throw Error('同网址独立灵感或来源保存失败');
  if (!inspirations[0].body.includes('&lt;script&gt;') || !inspirations[1].body.includes('同网址另一条选中文字')) throw Error('选中文本转义或保存失败');
  if (!row || !row.body.includes('独立收录正文')) throw Error('网页正文未保存');
  for (const keep of ['<strong>加粗</strong>', '<p>居中</p>', 'colspan="2"', 'let x = 1;\n  x++;']) {
    if (!row.body.includes(keep)) throw Error('正文结构丢失：'+keep);
  }
  for (const drop of ['data-app', 'class="wrap"', '<span>', 'position:', 'text-align:', '分享干扰']) {
    if (row.body.includes(drop)) throw Error('正文冗余未清除：'+drop);
  }
  if (saved?.content_type !== 'article' || !saved.body.includes('一个段落') ||
      !saved.body.includes('color:rgb(41, 77, 58)') || saved.body.includes('position:')) throw Error('选区正文或样式过滤不正确');
  // No AI reply until the native receipt is observed, including when the first
  // browser host is terminated immediately after that receipt.
  const asyncUrl = url + '-async';
  const capture = { url: asyncUrl, page: { ...page, url: asyncUrl } };
  const library = new DatabaseSync(join(dir, 'pagehub.sqlite3'));
  library.exec("PRAGMA busy_timeout=5000; ATTACH DATABASE '" + join(dir, 'sync-local.db').replaceAll("'", "''") + "' AS journal");
  const lookup = library.prepare('SELECT id,title,summary,tags,body FROM items WHERE url=?');
  const queued = library.prepare('SELECT page FROM journal.capture_queue WHERE item_id=?');
  let release, received;
  const gate = new Promise(resolve => { release = resolve; });
  const analyzing = new Promise(resolve => { received = resolve; });
  const server = createServer(async (req, res) => {
    req.resume();
    res.setHeader('Content-Type', 'application/json');
    if (req.url !== '/v1/chat/completions') return res.end('{}');
    received();
    await gate;
    res.end(JSON.stringify({ choices: [{ message: { content: JSON.stringify({ summary: '后台简介', tags: ['测试'] }) } }] }));
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let timer;
  try {
    library.prepare("INSERT INTO settings(key,value) VALUES ('ai_api_url',?),('deepseek_model','local-model')").run('http://127.0.0.1:' + server.address().port + '/v1');
    library.exec("INSERT INTO custom_tags(name) VALUES ('测试')");
    const start = performance.now();
    let elapsed;
    const receipt = await send(capture, (_, host) => {
      elapsed = Math.round(performance.now() - start);
      host.kill();
    });
    const initial = lookup.get(asyncUrl);
    if (receipt.data?.status !== 'created' || initial?.title !== page.title || initial.body ||
        JSON.parse(queued.get(initial.id).page).html !== page.html) throw Error('成功响应前未持久化页面');
    const resumed = send(capture);
    await Promise.race([analyzing, new Promise((_, reject) => {
      timer = setTimeout(() => reject(Error('中断任务未恢复')), 10000);
    })]);
    const duplicate = await send(capture);
    if (duplicate.data?.status !== 'exists' || lookup.get(asyncUrl).summary) throw Error('AI 未完成时重复收录处理错误');
    release();
    if ((await resumed).data?.status !== 'exists') throw Error('恢复时重复创建收藏');
    const final = lookup.get(asyncUrl);
    if (final.id !== initial.id || final.summary !== '后台简介' || final.tags !== '["测试"]' ||
        !final.body.includes('独立收录正文') || queued.get(initial.id)) throw Error('后台处理结果不完整：' + JSON.stringify(final));
    process.stdout.write(`本机确认耗时 ${elapsed} ms，AI 等待期间可重复提交，中断恢复及后台回填通过。\n`);
  } finally {
    clearTimeout(timer);
    release();
    server.close();
    library.close();
  }
  process.stdout.write('本机消息收录、正文保存、手选片段、文字灵感、重复保护和无效网址检查通过。\n');
} finally {
  if (dir.toLowerCase().startsWith(`${target.toLowerCase()}${sep}`)) rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 500 });
}
