"""Optional visual regression: install Playwright for Python and Chromium in a test environment.
Never connects to the native host, personal library, or configured sync providers.
Run: python tests/visual/workspace-smoke.py --output /tmp/pagehub-qa
"""
from playwright.sync_api import sync_playwright
import argparse, mimetypes
from pathlib import Path
from urllib.parse import urlparse
parser = argparse.ArgumentParser(description='PageHub workspace visual smoke test with synthetic data only.')
parser.add_argument('--output', type=Path, required=True, help='Directory for screenshots')
parser.add_argument('--browser', help='Optional Chromium executable path')
args = parser.parse_args()
args.output.mkdir(parents=True, exist_ok=True)
prefix = str(args.output / 'pagehub')
ROOT = Path(__file__).resolve().parents[2]
mock=r'''
const titles=['设计读书笔记：让复杂的事回归简单','Why good software feels effortless','开源工具收藏：地图与地理信息','Web 性能优化，从用户体验出发','从零开始搭建更安静的数字工作台','在浏览器里重新思考文章收录','城市地理与自然景观记录','Bilibili 视频：深入理解 WebView2'];
const tags=['AI学习','个人项目','前端设计与交互体验','技术基础','生活娱乐','开源项目','GIS 数据与制图','实用工具'];
const entries=titles.map((title,i)=>({id:'00000000-0000-4000-8000-'+String(100+i).padStart(12,'0'),title,url:'https://example.test/articles/'+i,summary:i===1?'A practical approach to making everyday software easier to use without sacrificing capability.':'保留重要的内容，减少噪音。对日常阅读、开发工具以及工作流程进行系统整理，记录可以真正复用的想法。',content_type:i===7?'video':'article',created_at:'2026-12-'+String(28-i).padStart(2,'0')+'T12:30:00Z',tags:[tags[i],tags[(i+2)%tags.length]],liked:i===1,archived:false,note_count:i===0?1:0}));
const notes=[{id:'note-1',item_id:entries[0].id,body:'用少量有意义的反馈，让人自然理解下一步。',anchor_text:'让复杂的事回归简单',created_at:'2026-12-28T12:30:00Z',tags:['前端设计与交互体验']}];
const w=new Proxy({}, {get:(_,k)=>async()=>k==='isMinimized'?false:()=>{}});
window.__TAURI__={window:{getCurrentWindow:()=>w},event:{listen:async()=>()=>{}},app:{getVersion:async()=> '1.3.0'},core:{invoke:async(cmd,args={})=>{switch(cmd){
case 'list_items':return {items:entries.filter(x=>!args.query||x.title.toLowerCase().includes(args.query.toLowerCase())),highlights:args.query?[args.query]:[]};
case 'list_desktop_tags':return tags;
case 'list_all_reader_notes':return notes;
case 'list_reader_notes':return notes.filter(n=>n.item_id===args.itemId);
case 'get_ai_settings':return {api_url:'',has_key:false,default_system_prompt:'',system_prompt:'',model_configured:false};
case 'get_mcp_settings':return {enabled:false,http_read:false,http_notes:false,stdio_notes:false,url:'http://127.0.0.1:8760',stdio_command:'pagehub-mcp',data_dir:'QA',stdio_log_path:'QA'};
case 'onedrive_client_id':return '';
case 'cloud_locations':return [{id:'qa-one',name:'OneDrive',provider:'onedrive',mode:'bidirectional',enabled:false},{id:'qa-baidu',name:'百度网盘',provider:'baidu',mode:'push',enabled:false,expired:true}];
case 'get_reader_item':return {...entries.find(x=>x.id===args.id),body:'mock',source_note:'',images:[]};
case 'render_markdown':return '<p>真正好的软件往往不会要求用户去理解其复杂的内部结构，而是专注于让复杂的事回归简单。</p><h2>信息与注意力</h2><p>我们每天都会在多个场景间切换。保持界面的一致性，可以帮助人们建立稳定的使用习惯：内容始终放在中央，工具始终出现在需要它的地方。</p><blockquote>好的设计，是让用户忘记工具本身。</blockquote><h2>将思考重新放在中心</h2><ul><li>收录资料并随时离线阅读。</li><li>对重要的片段进行批注。</li><li>将相似的灵感归类整理。</li></ul><p>专注不代表功能简单，而代表每个工具都有适当的位置和反馈。</p>';
default:return null}}}};
'''
with sync_playwright() as p:
 browser=p.chromium.launch(executable_path=args.browser,args=['--no-sandbox'])
 page=browser.new_page(viewport={'width':1320,'height':760},device_scale_factor=1)
 errors=[]
 page.on("pageerror",lambda e: errors.append(str(e)))
 page.add_init_script(mock)
 root=ROOT
 def serve(route):
  path=(root / urlparse(route.request.url).path.lstrip('/')).resolve()
  if not path.is_relative_to(root):
   route.abort(); return
  if path.is_dir(): path=path/'index.html'
  if path.is_file(): route.fulfill(status=200,content_type='text/javascript' if path.suffix=='.mjs' else (mimetypes.guess_type(path)[0] or 'application/octet-stream'),body=path.read_bytes())
  else: route.abort()
 page.route('http://127.0.0.1:8765/**',serve)
 page.goto('http://127.0.0.1:8765/src/')

 page.wait_for_timeout(400)
 assert page.locator('.item').count()==8
 assert page.locator('#count').inner_text()=='8 条'
 page.locator('#tag-filters .tag-filter',has_text='AI学习').click()
 assert page.locator('#filter-chips button').count()==1
 assert page.locator('.item').count()==2
 page.locator('#tag-filters .tag-filter',has_text='前端设计').click(modifiers=['Shift'])
 assert page.locator('#filter-chips button').count()==2
 assert page.locator('.item').count()==1
 page.locator('#clear-visible-filters').click()
 assert page.locator('.item').count()==8
 page.locator('#search').fill('Why')
 page.wait_for_timeout(300)
 assert page.locator('.item').count()==1
 page.locator('#search').fill('')
 page.wait_for_timeout(300)
 assert page.locator('.item').count()==8
 page.locator('.item-title').first.click()
 page.wait_for_timeout(300)
 assert page.locator('#reader-body').inner_text().startswith('真正好的软件')
 assert page.locator('#notes-count').inner_text()=='1'
 page.locator('#toggle-notes').click()
 assert page.locator('#reader-notes').is_visible()
 page.screenshot(path=prefix+'-notes-wide.png')
 page.locator('#close-notes').click()
 for w,h in [(1320,760),(1001,600),(1000,600),(820,500),(680,480),(480,480)]:
  page.set_viewport_size({'width':w,'height':h})
  page.wait_for_timeout(100)
  for sel in ['#window-minimize','#window-maximize','#window-close','#toggle-fullscreen','#reader-operations']:
   box=page.locator(sel).bounding_box()
   assert box and box['x']>=0 and box['x']+box['width']<=w+1, (w,sel,box)
  if w<=820:
   page.locator('#reader .sidebar-toggle').click()
   assert page.locator('#open-settings').is_visible()
   page.locator('#open-settings').click()
  else:
   page.locator('#open-settings').click()
  assert page.locator('#settings-hub').evaluate('(el)=>el.open'),w
  assert page.locator('#settings-hub button[data-settings-target]').count()==7
  if w in (680,480): page.screenshot(path=prefix+f'-settings-{w}.png')
  page.locator('#backup-now').click()
  assert page.locator('#backup-dialog').evaluate('(el)=>el.open')
  assert not page.locator('#settings-hub').evaluate('(el)=>el.open')
  page.locator('#close-backup').click()
  page.wait_for_timeout(100)
  assert page.locator('#settings-hub').evaluate('(el)=>el.open')
  page.locator('#close-settings').click()
  if w<=820:
   if page.locator('body').evaluate('(el)=>el.classList.contains("sidebar-open")'): page.locator('#reader .sidebar-toggle').click()
  page.screenshot(path=prefix+f'-reader-{w}.png')
  page.locator('#toggle-notes').click()
  assert page.locator('#reader-notes').is_visible()
  box=page.locator('#close-notes').bounding_box()
  assert box and box['x']>=0 and box['x']+box['width']<=w+1, (w,box)
  page.locator('#close-notes').click()
 page.set_viewport_size({'width':1320,'height':760})
 page.locator('#open-settings').click()
 for id,target,close in [
   ('open-reader-settings','reader-settings-dialog','close-reader-settings'),
   ('open-bookmark-import','bookmark-import-dialog','close-bookmark-import'),
   ('open-extension','extension-dialog','close-extension'),
   ('open-ai','ai-dialog','close-ai'),
   ('open-mcp','mcp-dialog','close-mcp'),
   ('open-about','about-dialog','close-about')
 ]:
  page.locator('#'+id).click()
  assert page.locator('#'+target).evaluate('(el)=>el.open'), target
  page.locator('#'+close).click()
  page.wait_for_timeout(60)
  assert page.locator('#settings-hub').evaluate('(el)=>el.open'), target
 page.locator('#close-settings').click()
 page.locator('#back').click()
 page.locator('[data-view=notes]').click()
 assert page.locator('.inspiration').count()==1
 page.locator('#open-add').click()
 assert page.locator('#add-dialog').evaluate('(el)=>el.open')
 assert page.locator('#clip-form').is_visible()
 print('visual and interaction checks passed; errors',errors)
 assert not errors,errors
 browser.close()
