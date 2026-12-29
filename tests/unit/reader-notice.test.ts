import { describe, expect, it } from 'vitest';
import { readerNoticePresentation } from '../../src/reader-notice.mjs';

describe('阅读区提示', () => {
  it('旧版更新失败记录不会留下孤立的正文提醒或 AI 节选提醒', () => {
    const legacy = '本次获取的内容不完整，已保留原有正文和图片。有 6 张图片无法保存（图片地址不是公共网络地址 6 张），正文中将显示替代文字。';
    const excerpt = '正文较长，已保留本地转换的完整 Markdown；AI 分析了正文中的部分片段。';
    expect(readerNoticePresentation(legacy + excerpt, 'warning', true).text).toBe('');
    const body = '未能滚动到文章末尾，网页正文可能缺少后续段落。已保留原有正文和图片。';
    expect(readerNoticePresentation(body + excerpt, 'warning', true).text).toBe(body);
  });
  it('实时离线计数替代旧的图片提示，保留其他收录提示', () => {
    for (const reason of ['', '（图片请求失败 3 张）']) {
      const notice = readerNoticePresentation(`有 3 张图片无法保存${reason}，正文中将显示替代文字。AI 服务未连接。`, 'warning', true);
      expect(notice).toMatchObject({ text: 'AI 服务未连接。', showAiActions: true });
    }
  });
  it('对保存的 AI 服务提示提供针对性的操作', () => {
    const notice = readerNoticePresentation('无法连接 AI 服务，请检查地址和网络；已保留提取的内容，可手工填写摘要和标签。', 'warning', true);
    expect(notice).toMatchObject({ title: 'AI 处理未完成', showAiActions: true });
    expect(notice.text).toContain('已保留提取的内容');
  });
  it('不把其他状态误标为 AI 服务故障', () => {
    expect(readerNoticePresentation('正文已保存。', 'success')).toMatchObject({ title: '操作完成', showAiActions: false });
    expect(readerNoticePresentation('正在后台读取网页', 'info')).toMatchObject({ title: '状态提示', showAiActions: false });
    expect(readerNoticePresentation('已取消导出。', 'info').title).toBe('状态提示');
    expect(readerNoticePresentation('AI 格式结果不完整，已保留原文。', 'warning', true).showAiActions).toBe(false);
    expect(readerNoticePresentation('', 'warning', true).showAiActions).toBe(false);
  });
});
