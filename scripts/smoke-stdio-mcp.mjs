// Windows end-to-end test: an isolated stdio server without the desktop app.
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync, unlinkSync } from 'node:fs';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { dirname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

if (process.platform !== 'win32') throw new Error('此联调脚本目前仅支持 Windows。');
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const target = realpathSync(join(root, 'src-tauri', 'target'));
const temporary = realpathSync(mkdtempSync(join(target, 'stdio-smoke-')));
if (!temporary.toLowerCase().startsWith(`${target.toLowerCase()}${sep}`)) throw new Error('测试目录不在预期范围。');
const binary = process.env.PAGEHUB_SMOKE_BINARY || join(target, 'release', 'pagehub-desktop.exe');
let child; let fixture;
try {
  const bridge = join(temporary, 'pagehub-mcp.exe');
  copyFileSync(binary, bridge);
  const oldDb = new DatabaseSync(join(temporary, 'pagehub.sqlite3'));
  oldDb.exec(`CREATE TABLE items(id INTEGER PRIMARY KEY, url TEXT UNIQUE, title TEXT NOT NULL, created_at TEXT NOT NULL);
    INSERT INTO items VALUES(42,NULL,'手写文章','2099-01-01 00:00:00');`);
  oldDb.close();
  fixture = createServer((_req, res) => { res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }); res.end('<title>独立收录测试</title><article><h1>独立收录测试</h1><p>隔离测试正文。优化数据库的查询性能。</p></article>'); });
  await new Promise((resolvePromise) => fixture.listen(0, '127.0.0.1', resolvePromise));
  const address = fixture.address();
  if (!address || typeof address === 'string') throw new Error('无法启动测试网页。');
  child = spawn(bridge, [], { windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, PAGEHUB_DATA_DIR: temporary } });
  let stderr = ''; child.stderr.on('data', (chunk) => { stderr += chunk; });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const call = async (message) => {
    child.stdin.write(`${JSON.stringify(message)}\n`);
    let timer;
    try {
      const line = await Promise.race([lines.next(), new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('stdio MCP 响应超时')), 30000); })]);
      if (line.done) throw new Error(`stdio MCP 提前退出：${stderr}`);
      const response = JSON.parse(line.value);
      if (response.error) throw new Error(response.error.message);
      return response.result;
    } finally { clearTimeout(timer); }
  };
  const init = await call({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'smoke', version: '1' } } });
  if (!init.protocolVersion) throw new Error('stdio 初始化失败');
  const version = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8')).version;
  if (init.serverInfo?.version !== version) throw new Error('MCP 版本与客户端不一致');
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  const tools = await call({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} });
  if (tools.tools.filter(tool => !tool.annotations?.readOnlyHint).map(tool => tool.name).join() !== 'pagehub_save') throw new Error('只有收录工具可写');
  for (const name of ['pagehub_list', 'pagehub_search', 'pagehub_read', 'pagehub_stats', 'pagehub_related', 'pagehub_get_notes', 'pagehub_search_notes', 'pagehub_list_tags']) {
    const tool = tools.tools.find(entry => entry.name === name);
    if (!tool?.annotations?.readOnlyHint) throw new Error(`缺少只读工具声明 ${name}`);
    if (name === 'pagehub_search' && !['scope', 'item_id'].every(key => tool.inputSchema.properties[key])) throw new Error('缺少片段检索参数');
    if (name === 'pagehub_read' && !['format', 'end_offset'].every(key => tool.inputSchema.properties[key])) throw new Error('缺少正文格式或范围参数');
    if (['pagehub_list', 'pagehub_search'].includes(name) && !['tags', 'liked', 'archived', 'date_from', 'content_type', 'has_notes', 'limit', 'offset'].every(key => tool.inputSchema.properties[key])) throw new Error(`筛选参数声明缺失 ${name}`);
  }
  const url = `http://127.0.0.1:${address.port}/article?secret=test-sensitive-query`;
  const save = await call({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'pagehub_save', arguments: { url } } });
  if (save.isError || JSON.parse(save.content[0].text).status !== 'created') throw new Error('独立收录失败');
  const duplicate = await call({ jsonrpc: '2.0', id: 4, method: 'tools/call', params: { name: 'pagehub_save', arguments: { url } } });
  if (JSON.parse(duplicate.content[0].text).status !== 'exists') throw new Error('重复收录保护失败');
  const search = await call({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'pagehub_search', arguments: { query: '独立收录测试' } } });
  if (search.isError || !search.content[0].text.includes('独立收录测试')) throw new Error('独立搜索失败');
  const db = new DatabaseSync(join(temporary, 'pagehub.sqlite3'));
  const row = db.prepare('SELECT id, title, body FROM items WHERE url = ?').get(url);
  if (save.structuredContent?.id !== row.id || duplicate.structuredContent?.id !== row.id || search.structuredContent?.items?.[0]?.id !== row.id) throw new Error('结构化结果缺少收藏 ID');
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[48][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  const migrated = db.prepare('SELECT id FROM items WHERE url IS NULL').get();
  if (!uuid.test(row.id) || !uuid.test(migrated.id) || row.id === migrated.id) throw new Error('UUID 迁移或生成失败');
  const backups = readdirSync(join(temporary, 'backups')).filter(name => name.startsWith('pre-uuid-'));
  if (backups.length !== 1) throw new Error('应仅生成一次升级前备份');
  const backup = new DatabaseSync(join(temporary, 'backups', backups[0]), { readOnly: true });
  if (backup.prepare('SELECT id FROM items').get().id !== 42) throw new Error('升级前备份未保留数字主键');
  backup.close();
  const journal = new DatabaseSync(join(temporary, 'sync-local.db'), { readOnly: true });
  const changes = journal.prepare("SELECT entity_id, operation FROM sync_changes WHERE entity_type='article'").all();
  journal.close();
  if (changes.length !== 1 || changes[0].entity_id !== row.id || changes[0].operation !== 'create') throw new Error('迁移或重复收录产生了错误的变更记录');
  db.exec(`UPDATE items SET tags='["数据库","Rust"]', liked=1;
    UPDATE items SET content_type='note',tags='["rust"]' WHERE url IS NULL;`);
  const oldArticle = '<!--pagehub:html-->\n<!--pagehub:article-->\n<section style="background-color:white;font-size:16px"><p>📚旧版已收录的微信文章，测试跨越标签的文字和翻页边界。</p><h2><br></h2><blockquote><blockquote><section><p><strong><span style="color:white">引入依赖</span></strong></p></section></blockquote></blockquote><p>使用 Apache Tika 解析文档。</p><pre><code>第一行<br>&nbsp;&nbsp;第二行</code></pre><h2>下一节</h2><p>结束</p></section>';
  db.prepare('UPDATE items SET body=?,url=? WHERE content_type=?').run(oldArticle, 'https://mp.weixin.qq.com/s/test-fixture', 'note');
  db.prepare('INSERT INTO reader_notes (item_id, body, anchor_text) VALUES (?,?,?)').run(row.id, '私人测试批注', '查询性能');
  const clock = () => db.prepare('SELECT updated_ms FROM sync_clock WHERE id=1').get().updated_ms;
  const before = clock();
  const dataVersion = () => db.prepare('PRAGMA data_version').get().data_version;
  const beforeQueries = dataVersion();
  const invoke = async (id, name, args) => {
    const result = await call({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } });
    if (result.isError) throw new Error(result.content[0].text);
    return JSON.parse(result.content[0].text);
  };
  const [hit] = await invoke(6, 'pagehub_search', { query: '独立 正文', limit: 1 });
  if (hit?.id !== row.id || !hit.snippet?.includes('隔离测试正文')) throw new Error('缺少正文片段');
  const first = await invoke(7, 'pagehub_read', { id: hit.id, offset: 0, limit: 3 });
  const last = await invoke(8, 'pagehub_read', { id: hit.id, offset: first.next_offset });
  const md = first.body + last.body;
  if (first.next_offset !== 3 || last.next_offset !== null || first.body_format !== 'markdown' || first.source_format !== 'html' || /<p>|<!--pagehub:/.test(md) || !md.includes('隔离测试正文') || [...md].length !== first.total_chars) throw new Error('分页读取不完整');
  await invoke(9, 'pagehub_list_tags', {});
  const [segmented] = await invoke(10, 'pagehub_search', { query: '数据库性能优化' });
  if (segmented?.id !== row.id || !segmented.snippet?.includes('优化数据库的查询性能')) throw new Error('中文分词检索失败');
  const listing = await invoke(11, 'pagehub_list', {tags:['Rust'],limit:1});
  if (listing.next_offset !== 1 || listing.items[0].content_type !== 'note') throw new Error('分页浏览失败');
  const filtered = await invoke(12, 'pagehub_search', {query:'数据库性能优化', liked:true, archived:false, has_notes:true, tags:['Rust','数据库']});
  if (filtered.length !== 1 || filtered[0].id !== row.id) throw new Error('组合筛选失败');
  const related = await invoke(13, 'pagehub_related', {id:row.id});
  if (related.items[0].id !== listing.items[0].id) throw new Error('相关文章匹配失败');
  const stats = await invoke(14, 'pagehub_stats', {});
  if (stats.total !== 2 || stats.annotations !== 1 || stats.permissions.read_notes || !stats.permissions.read_body) throw new Error('资料库统计或权限错误');
  const denied = async (id, name, args) => {
    const result = await call({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } });
    if (!result.isError || JSON.stringify(result).includes('私人测试批注')) throw new Error(`权限未生效 ${name}`);
  };
  await denied(15, 'pagehub_get_notes', {id:row.id});
  await denied(16, 'pagehub_search_notes', {query:'查询'});
  const consent = join(temporary, 'mcp-stdio-notes.enabled');
  writeFileSync(consent, '1');
  const notes = await invoke(17, 'pagehub_search_notes', {query:'私人 性能'});
  if (notes.items[0]?.item_id !== row.id || notes.items[0]?.body !== '私人测试批注') throw new Error('批注查询失败');
  const allNotes = await invoke(18, 'pagehub_get_notes', {id:row.id});
  if (allNotes.items[0]?.anchor_text !== '查询性能') throw new Error('批注原文读取失败');
  unlinkSync(consent);
  await denied(19, 'pagehub_get_notes', {id:row.id});
  const fromUrl = await invoke(20, 'pagehub_read', {url});
  if (!fromUrl.has_body || fromUrl.id !== row.id || fromUrl.body !== md || !fromUrl.tags.includes('Rust')) throw new Error('按原文网址读取失败');
  await denied(21, 'pagehub_read', {url: url + '-missing'});
  if ((await invoke(22, 'pagehub_stats', {})).total !== 2) throw new Error('按网址查找不应新增收藏');
  for (const [index, scope] of ['section', 'paragraph'].entries()) {
    const [passage] = await invoke(23 + index * 2, 'pagehub_search', {query:'数据库性能优化', item_id: row.id, scope});
    if (passage?.scope !== scope || passage.id !== row.id || !passage.heading_path.includes('独立收录测试')) throw new Error('缺少章节路径或命中位置');
    const selected = await invoke(24 + index * 2, 'pagehub_read', {id: passage.id, offset: passage.offset, end_offset: passage.end_offset});
    if (!selected.body.includes('隔离测试正文') || selected.body.includes('独立收录测试') !== (scope === 'section') || selected.next_offset !== null) throw new Error('章节或段落定位失败');
  }
  const plain = await invoke(27, 'pagehub_read', {id: row.id, format: 'text'});
  const html = await invoke(28, 'pagehub_read', {id: row.id, format: 'html'});
  if (plain.body.includes('#') || !plain.body.includes('隔离测试正文') || !html.body.includes('<p>')) throw new Error('正文格式转换失败');
  const [legacy] = await invoke(29, 'pagehub_search', {query: 'Tika', scope: 'section'});
  const excerpt = await invoke(30, 'pagehub_read', {id: legacy.id, offset: legacy.offset, end_offset: legacy.end_offset});
  if (!excerpt.body.startsWith('## 引入依赖') || !excerpt.body.includes('第一行\n  第二行') || excerpt.body.includes('下一节')) throw new Error('旧版 HTML 按章节读取失败');
  if (db.prepare('SELECT body FROM items WHERE id=?').get(legacy.id).body !== oldArticle) throw new Error('读取覆盖了已保存正文');
  if (before !== clock()) throw new Error('只读操作改变了同步时间');
  if (beforeQueries !== dataVersion()) throw new Error('只读工具写入了主数据库');
  db.close();
  if (row?.title !== '独立收录测试' || !String(row.body).includes('隔离测试正文')) throw new Error('数据未保存到本地数据库');
  child.stdin.end();
  await new Promise((resolvePromise, reject) => { child.once('exit', (code) => code === 0 ? resolvePromise() : reject(new Error(`stdio 退出失败：${code} ${stderr}`))); });
  child = undefined;
  const logText = readFileSync(join(temporary, 'logs', 'pagehub-mcp.log'), 'utf8');
  const events = logText.trim().split('\n').map((line) => JSON.parse(line));
  if (!events.some((entry) => entry.event === 'process_started') || !events.some((entry) => entry.event === 'save_result' && entry.details.status === 'created') || !events.some((entry) => entry.event === 'save_result' && entry.details.status === 'exists') || !events.some((entry) => entry.event === 'tool_completed' && entry.details.tool === 'pagehub_search') || !events.some((entry) => entry.event === 'process_stopped')) throw new Error('stdio MCP 调用日志不完整');
  if (['test-sensitive-query','隔离测试正文','私人测试批注','私人 性能'].some(value => logText.includes(value))) throw new Error('stdio MCP 日志包含不应记录的数据');
  process.stdout.write('升级前备份、UUID 迁移、本地变更记录、stdio MCP 九个工具、结构化分页、只读声明、批注授权与撤销、同步时间和日志检查通过。\n');
} finally {
  if (child && child.exitCode === null) { child.kill(); await new Promise((resolvePromise) => child.once('exit', resolvePromise)); }
  if (fixture) await new Promise((resolvePromise) => fixture.close(resolvePromise));
  if (realpathSync(temporary).toLowerCase().startsWith(`${target.toLowerCase()}${sep}`)) rmSync(temporary, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
}
