# PageHub · Microsoft Edge 加载项更新

在 Partner Center 更新[原有的 PageHub 扩展](https://microsoftedge.microsoft.com/addons/detail/phnicdbfpkjcbfgfbgijaaclmfncibdk)。Store ID 为 `0RDCKB03G6KZ`，Product ID 为 `2911fadc-6571-4356-a376-c98322bce951`。

1. 先提供新版 Windows 安装程序。1.0.1 首次将商店 CRX ID `phnicdbfpkjcbfgfbgijaaclmfncibdk` 注册到本机消息白名单。旧用户也需要运行安装程序。
2. 在原产品创建更新，在 **Packages** 上传仓库中的 `extension/pagehub-edge-submission.zip`。本次包版本为 0.2.1。上传前确认版本号高于线上版本。素材压缩包、手动安装 ZIP 和 CRX 均不用于此处。
3. 处理完成后查看 **Store listings**。清单默认语言为 `zh_CN`，另含 `en_US`。如果两个语言行都已显示，直接编辑各行即可。若简体中文尚未列出，请检查 **Add a language**。若仍只有英文且选项置灰，先核对 Packages 中的版本和文件名，确认上传的是本次 ZIP。保留原有英文条目。参见[微软关于只识别到一种语言的说明](https://learn.microsoft.com/zh-cn/microsoft-edge/extensions/publish/publish-extension)。
4. 复制各语言目录的 `description.txt` 到 Description。两个语言共用 `logo-300x300.png`。小宣传图选 `promo-small-440x280.png`，大宣传图选 `promo-large-1400x560.png`。按 01–06 顺序上传对应语言的 1280 × 800 截图。
5. 检查隐私披露和测试说明。提交审核前，在已运行新版安装程序的电脑上用商店版扩展收录普通文章，确认客户端中能找到它。

建议中文搜索词为「网页收藏」「稍后阅读」「网页剪藏」「离线阅读」「阅读笔记」「本地资料库」「PageHub」。英文可用 PageHub、web clipper、read later、offline reading、bookmarks、annotations、local library。

## 重新打包

在仓库根目录用 PowerShell 7 运行以下命令。商店版会去掉用于固定本地加载 ID 的公钥。手动加载版需要保留公钥，由桌面端导出或发布工作流生成。

```powershell
./scripts/pack-extension.ps1 -OutFile extension/pagehub-edge-submission.zip
```

## 画面来源

Logo 根据项目 ICO 的 256 像素原图重绘，矢量源文件为 `src/pagehub.svg`。第 1 张为工具栏操作示意，深绿色区域是图解。第 2–6 张用客户端前端和示例文章在 Edge 中渲染。英文图片保留中文桌面界面。大小宣传图共用内置图像生成工具制作的纸雕插画，文字与标识单独排版。

<details>
<summary>插画生成提示词</summary>

Use case: ads-marketing. A premium editorial still life for a browser web clipper and reading archive, a panoramic 2.5:1 landscape banner background. Create a beautifully art-directed tactile paper sculpture photographed in a studio. On the RIGHT side ONLY, centered at 73 percent of the width, a compact dimensional deep petrol pine-green accordion file pocket with slightly rounded corners standing upright at an elegant three-quarter angle, with a SINGLE small ivory bookmark ribbon cutout on its front. A few beautifully staggered cream-colored browser window sheets with three tiny embossed dots on their top left, simple abstract horizontal printed rules, and a beautiful tiny two-tone risograph landscape illustration of a sun and mountain ridges peek out of the folder. One confident vermilion-orange ribbon bookmark hangs over one page. Restrained palette of forest green, ivory, misty jade and one orange accent. Strong oblique sunlight from upper left casting precise long soft-edged shadows to the right onto a seamless pale luminous mint paper backdrop. Subtle paper grain. Meticulous, graphic, contemporary and calm like a designer stationery catalogue. CRITICAL: leave entire left 48% completely empty pale mint for later typography. Entire paper sculpture is visible with generous space above and below and at right, no cropping. No typography, no text or lettering at all, no logos or watermarks, no pencils or extra objects, no people, no additional panels, no border.

</details>
