# PageHub 产品介绍页

这是独立的纯静态网站。将仓库导入 Vercel 时，把 Root Directory 设置为 `website`，Framework Preset 选择 Other，无需构建命令，输出目录留空即可。也可以将此目录直接部署为静态网站。

官网和桌面端的“下载最新版”都指向 [GitHub Latest 的 Windows 安装包](https://github.com/yqjc2003/pagehub/releases/latest/download/PageHub-Windows-Setup.exe)。在 [Releases](https://github.com/yqjc2003/pagehub/releases) 中可以按版本和构建序号下载历史安装包。原来的 `desktop-latest` 保留最后一次发布的文件。

## 发布 Windows 安装包

在 `develop` 中同步更新 `src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock` 和 `package.json` 的版本号，合入 `main` 即可。GitHub Actions 需要仓库内容写入权限和创建标签的权限。

- 合入 `main` 的改动全部位于 `website/` 时，Vercel 照常部署网站，GitHub Actions 跳过桌面端发布。无需在提交信息中添加 `[skip actions]`。
- 推送到 `main` 时只要包含 `website/` 之外的文件，就会触发桌面端发布。推送 `v*` 标签和手动运行 Windows 工作流不受路径过滤影响。新版本首次在分支顶端发布时自动创建如 `v1.1.0` 的标签。
- 已有版本标签时，使用如 `desktop-v1.1.0-build.20.2` 的独立标签，表示第 20 次工作流运行的第 2 次尝试。重跑旧提交也会独立留档，只有发布时仍位于 `main` 顶端的构建才会标记为 Latest。
- 手动推送的 `v主版本.次版本.修订版本` 标签必须指向 `main` 上的提交且与 Tauri 版本一致。手动标签、浏览器扩展和 Skill 的发布均不会接管 Latest。
