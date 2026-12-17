# PageHub

静下心来，专注阅读。

PageHub 是本地优先的桌面收藏与阅读应用，用于收录链接、阅读文章和整理笔记。客户端基于 Rust 和 Tauri，使用操作系统自带的 WebView，不内嵌 Chrome，也不依赖在线账号或托管后端。收藏保存在本机 SQLite 中。

## 主要功能

- 收录文章链接、视频链接、代码库及手写 Markdown 笔记。客户端提取网页正文、公开代码库 README 或可读取的视频介绍；无法提取时仍可保存链接并手工补充信息。
- 离线阅读已保存的 Markdown 正文和本地图片，调整字体、字号、文字颜色和背景，并自动记录阅读位置。音频和视频不会保存到本地。
- 使用已有标签、喜欢和归档整理内容。支持标签组合筛选和中文全文搜索。在阅读器中选择文字或代码可添加批注，并在「笔记」中按文章查看。
- 可选配置 OpenAI 兼容的 AI 服务，生成摘要、从已有标签中选择最多三个标签，并在条件允许时优化 Markdown 排版；不配置 AI 也可以保存内容。
- 支持 Agent 通过本地 MCP 收录网址、检索收藏和分页读取文章。浏览器扩展通过本机程序收录当前页面。

图片保存有数量和大小限制；需要登录或依赖 JavaScript 渲染的网站可能无法完整读取。启用 AI 后，参与分析的网页内容会发送给所配置的服务。

## 开始使用

[下载最新版 Windows 安装包](https://github.com/yqjc2003/pagehub/releases/latest/download/PageHub-Windows-Setup.exe) · [查看历史版本和构建记录](https://github.com/yqjc2003/pagehub/releases)

Windows 环境需要 Node.js、pnpm、Rust、Microsoft C++ Build Tools（含 Windows SDK）和 WebView2 Runtime。安装后在项目根目录运行：

```sh
pnpm install
pnpm desktop:dev
```

如需 AI 功能，可在「设置 → AI 设置」中配置兼容服务的 API 地址、密钥和模型。点击「＋」收录网址或手写文章。通过 HTTP MCP 收录时需要保持桌面客户端运行；stdio MCP 可独立运行。

```sh
pnpm build                 # 构建桌面程序，不生成安装包
pnpm desktop:build         # 生成 Windows NSIS 安装程序
pnpm lint
pnpm typecheck
pnpm test
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

Windows 安装程序生成在 `src-tauri/target/release/bundle/nsis/`。首次构建可能下载 NSIS 打包工具。安装程序使用系统 WebView2 Runtime；如果电脑尚未安装，可能需要联网安装该运行时。

## 全文搜索

输入单字、连续词组或网址即可检索标题、标签、摘要、网址和保存的 Markdown 正文，包含手写文章。阅读批注不参与索引。

从 1.1.0 起，桌面搜索与 MCP 共用内置的 `jieba-rs` 词典和逐字索引。纯中文查询能切分成多个双字或更长的词时，也会在标题、摘要和正文中查找同时包含这些词的文章。例如，搜索“数据库性能优化”也能找到“优化数据库的查询性能”。原文连续匹配仍参与排序。单字、词内片段、网址和代码保留原样匹配。

多个关键词用空格分隔，需全部命中，可以分布在不同字段。比如输入 `Rust 并发`，可以找到标题含 Rust、正文含“并发”的文章。

搜索时默认使用 SQLite FTS5 的 BM25 相关性排序，标题和标签权重更高。列表会显示命中的正文片段，可在列表设置中改为时间排序。清空搜索后恢复原有排序。首页、归档等视图和标签筛选仍然生效。

首次搜索时在本机建立 `indexes/fulltext-v1.db`。升级到 1.1.0 后，首次搜索会自动重建旧版逐字索引，资料较多时首次查询会稍慢。后续查询按文章版本标记增量更新。倒排索引不进入备份或云同步，主库只为此记录每篇文章的版本标记。退出应用和所有 MCP 进程后可以删除索引文件，下次搜索会自动重建。无需 AI、网络或向量模型。

## 本地 MCP、Skill 与浏览器扩展

在客户端「设置 → MCP 设置」启用服务。服务默认关闭，仅监听 `127.0.0.1:46917`，随客户端退出而停止；开启后下次启动客户端会自动恢复。本机程序无需密钥即可访问服务。

MCP 客户端使用 Streamable HTTP 连接 `http://127.0.0.1:46917/mcp`。默认允许收录、搜索和查看标签。若需读取正文，在「设置 → MCP 设置 → HTTP 连接」勾选「允许 HTTP 客户端读取正文和搜索片段」并保存。此权限仅在本机生效，开启后本机其他程序也可读取正文。

也可以使用 stdio 接入。打开「设置 → MCP 设置」，复制其中生成的 `mcpServers` 配置，客户端会按需启动 `pagehub-mcp.exe`。它直接访问本地数据，可读取正文，不需要运行 PageHub 或启用 HTTP 服务。更新应用后请重新复制配置。仅连接受信任的客户端，云端模型可能接收客户端读取的内容。

只有 `pagehub_save` 会写入收藏，其余八个工具均为只读。搜索会维护本机索引，不改动文章、阅读状态或云同步时间。阅读批注和划线原文默认不开放。可在「设置 → MCP 设置」分别为 HTTP 和 stdio 开启批注权限，保存后下次调用生效。HTTP 还需允许读取正文，关闭正文授权会同时撤销 HTTP 批注权限。权限适用于本机使用相同连接方式和资料库的所有客户端，不随云同步或备份迁移。

| MCP 工具 | 示例参数 | 返回内容 |
| --- | --- | --- |
| `pagehub_stats` | `{}` | 收藏、喜欢、归档、手写文章、批注和标签的数量。通过 `permissions.read_body`、`permissions.read_notes` 查看当前连接的读取权限 |
| `pagehub_list` | `{"tags":["Rust"],"liked":true,"archived":false}` | 按收录顺序从新到旧列出收藏，不返回正文 |
| `pagehub_search` | `{"query":"Rust 并发","limit":10,"offset":0}` | 收藏数组，跨视图检索，包含归档。正文命中且已授权时提供 `snippet` 和 `snippet_offset`。省略查询词按最新收录排序。默认 10 条，最多 50 条 |
| `pagehub_read` | `{"id":12,"offset":0,"limit":4000}` 或 `{"url":"https://example.com/"}` | 用 ID 或完整网址读取本机 Markdown 正文、标题、原始网址、类型、标签及收藏状态。按字符分页，默认 4000 字符，最多 12000 字符。将 `next_offset` 用作下一页的 `offset`，为 `null` 时结束 |
| `pagehub_list_tags` | `{}` | 已有标签 |
| `pagehub_related` | `{"id":12}` | 按共同标签数降序列出其他收藏，返回 `shared_tags`。无共同标签则返回空列表 |
| `pagehub_get_notes` | `{"id":12}` | 指定文章的批注和划线原文，按最新添加排序，需批注授权 |
| `pagehub_search_notes` | `{"query":"缓存 性能","item_id":12}` | 在批注正文和划线原文中查找全部关键词，按字面匹配。省略 `item_id` 搜索全部批注，需批注授权 |
| `pagehub_save` | `{"url":"https://example.com/"}` | 新增和已有收藏均返回 `id`，重复收录不会覆盖已有内容 |

`pagehub_read` 的 `id` 和 `url` 二选一。按网址查找时需保留原有查询参数和片段。没有对应收藏时返回错误，已有收藏但未保存正文时返回 `has_body: false`。读取不会重新抓取网页或自动收录。

`pagehub_list` 和 `pagehub_search` 均支持组合筛选。可传 `tags`（须包含全部指定标签）、`liked`、`archived`、`has_notes`（有无批注）、`content_type`（article、website、video、note、profile、repo、github_repo）及 `date_from`、`date_to`（按本机日期 YYYY-MM-DD，包含起止日）。手写文章用 `content_type: "note"` 查询。文章检索和读取不返回批注内容。

列表类工具在 `structuredContent` 中返回 `items`、`offset` 和 `next_offset`。将 `next_offset` 传给下一次的 `offset`，为 `null` 时结束。默认每页 10 条，最多 50 条。批注每页默认 3 条，最多 10 条。为兼容已有客户端，`pagehub_search` 的文本结果仍是数组。

[PageHub Skill](skills/pagehub/SKILL.md) 可将网址交给正在运行的客户端。Windows 下执行 `pnpm skill:install` 可为当前用户安装 Skill。

请先运行 PageHub 1.0.1 或更高版本的 Windows 安装程序，再用 Edge 从 [Microsoft Edge 加载项商店](https://microsoftedge.microsoft.com/addons/detail/phnicdbfpkjcbfgfbgijaaclmfncibdk) 获取扩展。升级旧版客户端时也需要运行安装程序，以便注册商店版的本机通信权限。Chrome 用户可在「设置 → 浏览器插件 → Chrome 或手动安装」中导出 ZIP。点击扩展图标或在网页空白处右键选择「收录」即可保存当前页面。扩展通过 Native Messaging 按需启动本机收录程序，无需运行客户端或启用 MCP。消息上限为 32 MiB。

## 数据与限制

SQLite 数据库和归档图片位于应用的本地数据目录，AI 密钥保存在该目录的 `.env.local`；阅读位置保存在本地 WebView 存储中。开发或隔离测试可使用环境变量 `PAGEHUB_DATA_DIR` 指定其他绝对路径，此操作不会迁移已有数据。

Windows 资料库位于 `%LOCALAPPDATA%\tech.sxyicheng.pagehub\library`，数据库名为 `pagehub.sqlite3`。升级前退出旧客户端和 MCP 进程。首次打开时会复制旧版资料库、离线图片、备份和服务设置；安装程序会迁移已有的 WebView2 阅读记录。升级后请重新复制 stdio 配置，并重新加载新版浏览器扩展。

在「备份与同步」中选择百度网盘、OneDrive 或 WebDAV，分别添加多个账号或目录。第一个位置为主库，其他位置为从库。主库按设置的方向同步，成功后依次向从库写入快照。从库数据较新时跳过覆盖。点「设为主库」可直接切换到双向同步，原主库改为从库。自动同步在启动时和之后每小时运行，需要开启主库和相应从库的自动同步。「同步全部」包含关闭自动同步的位置。

WebDAV 使用 `app/pagehub/`，百度网盘使用 `/apps/PageHub/`。各位置独立保存 `pagehub.db`、`pagehub.sync.json` 和引用的 `assets/` 图片。不同的百度位置请授权不同账号，同一账号共用固定目录。首次同步会检查可访问的旧备份，按同步方向和更新时间处理；新快照写入 PageHub 目录。百度开放平台应用需要有 `/apps/PageHub` 的写权限。如果新授权无法读取旧目录，请先将旧目录里的数据库、同步记录和 assets 移入新授权目录，保留文件名。

### OneDrive 个人版

PageHub 已内置 OneDrive 应用 ID，使用者无需注册 Azure。在「备份与同步 → 云端同步 → 添加位置 → OneDrive」中选择同步方式，点击「连接 OneDrive」，在系统浏览器中登录个人 Microsoft 账号。授权后回到 PageHub 查看结果。开启自动同步时保存位置后会立即同步。旧托管服务的数据不会自动迁移。

PageHub 通过 Microsoft Graph 读写[应用文件夹](https://learn.microsoft.com/graph/onedrive-sharepoint-appfolder)，通常为 `Apps/PageHub/`。设备间需要使用同一应用 ID 和同一账号。数据库快照上限为 512 MiB，图片独立保存。Windows 使用当前用户的 DPAPI 加密保存令牌。移除位置会清除本机配置，云端文件仍会保留。可在 Microsoft 账号中撤销授权。

自行构建如需使用独立的应用文件夹，可在 [Microsoft Entra 管理中心](https://entra.microsoft.com/) 注册支持个人 Microsoft 账号的应用。选择「移动和桌面应用程序」平台，重定向 URI 填 `http://localhost`，不固定端口。使用 Microsoft Graph 委托权限 `Files.ReadWrite.AppFolder` 和 `offline_access`。客户端采用授权码和 PKCE，无需创建密钥。构建或运行前可设置环境变量 `PAGEHUB_ONEDRIVE_CLIENT_ID` 来覆盖默认客户端 ID。已有位置继续使用首次授权时的 ID。

## 收录与阅读

新增链接时，应用先解析 HTML，必要时使用后台内嵌浏览器；遇到持续的登录或验证要求时会显示窗口供用户处理。该浏览器使用数据目录下的独立会话，不读取 Edge 登录状态。网页仍可能无法提取；可以只保存链接并手工补充信息。重复收录不会覆盖已有收藏。

文章图片支持 PNG、JPEG、GIF、WebP，每篇最多 24 张、每张不超过 2 MiB、合计不超过 8 MiB；无法保存的图片会提示。音频和视频不会离线保存。图片下载只连接经过校验的公网地址；本机 DNS 返回虚拟地址时，应用可能通过 Google 公共 DNS 的 HTTPS 接口查询图片域名。

阅读器支持修改 Markdown 正文、添加文字、代码和图片批注、查看按文章分组的笔记，以及导出 Markdown 或 PDF。导出时可选择保存位置；Markdown 包含保存的图片，Windows PDF 由 WebView2 生成。阅读位置保存在本机 WebView 存储中，清除该存储会丢失阅读位置。

## AI、隐私与备份

AI 设置支持 OpenAI 兼容的 API 地址、模型、密钥及自定义系统提示词；本机 Ollama 可不填写密钥。未配置或请求失败时仍可保存本地提取的内容。分析时会根据模型上下文预算发送网页标题、文章的 H1/H2 标题、开头正文片段及所有已有标签，移除正文中的图片、链接等资源地址；完整正文和图片仍保存在本地。Ollama 优先使用已加载模型的实际上下文长度，无法确定时采用保守默认值。程序会为输出保留空间，使用保守估算并在上下文超限时缩小内容重试；若全部标签和系统提示词无法放入上下文，会提示用户调整设置，不会静默丢弃标签。本地模型耗尽思考额度而未返回结果时会尝试关闭思考后重试。

AI 诊断弹窗默认关闭，可在「AI 设置」中勾选启用；提示词与模型响应详情只保留在当前会话中，关闭诊断时清除。脱敏诊断日志继续保存在本机，不包含提示词、响应正文或 API Key。

云同步实际上传或还原前，应用会更新本地恢复文件 `backups/pagehub-cloud-sync-latest.sqlite3`。手动导出、云同步和本地恢复副本均保留 MCP 设置，排除 AI 配置和密钥。还原时保留本机的 AI 配置和密钥。stdio MCP 日志位于数据目录的 `logs/pagehub-mcp.log`，记录的 URL 省略查询参数和片段，但仍可能包含路径。

升级后首次打开资料库时，应用会把旧库中的图片写入数据目录下的 `assets/<哈希前两位>/<SHA-256>`，校验后压实 SQLite。百度网盘和 WebDAV 各自只补传缺少的图片，再发布正文和图片索引。新设备先恢复文章，图片滚动到可见区域时下载并缓存，离线时可阅读正文和已缓存图片。使用同一云端资料库的设备都需要升级。

本地同步恢复文件依赖同目录树下的资源库或对应云盘。跨设备、离线归档请使用「导出备份」，导出的 ZIP 包含 `pagehub.db`、`pagehub.sync.json` 和 `assets/`，每张引用的图片只保存一份。旧版完整备份仍可还原。为保留历史快照引用的图片，删除文章只删除引用，已保存的资源文件继续保留。

## 项目结构

`src/` 存放桌面应用的 HTML、CSS 和 JavaScript；`src-tauri/` 是 Rust 和 Tauri 工程，其中 `src/main.rs` 是桌面启动入口。`extension/` 是浏览器扩展，`skills/` 是本地收录技能，`tests/` 存放测试，`website/` 是产品落地页。

## 许可

[Apache License 2.0](LICENSE)
