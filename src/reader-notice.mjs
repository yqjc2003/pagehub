import { readerNotice } from './image-archive.mjs';

export function readerNoticePresentation(message, kind = 'warning', allowActions = false) {
  // Offline counts come from the current body and verified files, including
  // archives saved by older versions. Keep unrelated capture/AI diagnostics.
  const raw = String(message || '').trim();
  const text = allowActions ? readerNotice(raw) : raw;
  const aiIssue = allowActions && /AI\s*(?:服务|模型)/i.test(text);
  return {
    text,
    title: aiIssue ? 'AI 处理未完成' : ({ warning: '处理提醒', info: '状态提示', success: '操作完成' })[kind],
    showAiActions: !!text && aiIssue,
  };
}
