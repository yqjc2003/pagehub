# Windows 安装包

修改桌面应用后，在结束任务前打包 Windows NSIS 安装程序。优先运行 `pnpm desktop:build`。如果本机已安装项目依赖且 Corepack 无法启动 pnpm，在 PowerShell 中运行 `& node_modules/.bin/tauri.cmd build --bundles nsis`。

确认 `src-tauri/target/release/bundle/nsis/` 下的安装程序由本次构建生成，并在回复中提供文件路径。构建失败时说明失败原因。

# 分支与正式发布

日常开发和提交使用 `develop` 分支。正式发布时，从 `develop` 向 `main` 发起 Pull Request，合并后再发布。不要直接向 `main` 提交或推送。

# Git 自动提交

每次完成修改后，自动执行 `git commit`，无需等待用户再次要求。提交前核对变更范围，只提交本次任务相关的修改。仅在用户明确要求时执行 `git push`。

多个对话会话共用同一工作区时，按会话分别提交。若多个会话修改了同一文件，按变更块暂存，保留其他会话的未完成修改。用户要求推送多个会话的改动时，按会话分别推送，并核对远端分支是否包含对应提交。

# Git 提交信息

生成或编写 Git 提交信息时，遵循 Conventional Commits 格式：`<type>(<scope>): <description>`。scope 可省略；破坏性变更在 type 或 scope 后添加 `!`，或在正文中使用 `BREAKING CHANGE:` 说明。type 使用 `feat`、`fix`、`docs`、`style`、`refactor`、`perf`、`test`、`build`、`ci`、`chore` 或 `revert`，按实际变更选择。首行使用简洁、具体的描述，冒号后保留一个空格，不以句号结尾。需要补充背景或影响时，首行后空一行再写正文。
