export function readerNoticePresentation(message, kind = 'warning', allowActions = false) {
  // Offline counts come from the current body and verified files, including
  // archives saved by older versions. Keep unrelated capture/AI diagnostics.
  let text = String(message || '').trim();
  if (allowActions && !text.includes('已保留原有正文和图片')) {
    text = text.replace(/有\s*\d+\s*张图片无法保存(?:（[^）]*）)?(?:，正文中将显示替代文字)?。/g, '').trim();
  }
  const aiIssue = allowActions && /AI\s*(?:服务|模型)/i.test(text);
  return {
    text,
    title: aiIssue ? 'AI 处理未完成' : ({ warning: '处理提醒', info: '状态提示', success: '操作完成' })[kind],
    showAiActions: !!text && aiIssue,
  };
}
