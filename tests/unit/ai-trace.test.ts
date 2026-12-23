import { expect, it } from 'vitest';
import { updateAiTrace } from '../../src/ai-trace.mjs';

it('新调用覆盖旧记录，迟到的响应和清除后的事件不会恢复旧记录', () => {
  const first = updateAiTrace(null, { id: 'a', stage: 'started', prompt: 'old' });
  const response = { id: 'a', stage: 'response', content: 'old', reasoning: 'old' };
  const latest = updateAiTrace(updateAiTrace(first, response), { id: 'b', stage: 'started', prompt: 'new' });
  expect(latest).toMatchObject({ prompt: 'new', reasoning: '', result: '' });
  expect(updateAiTrace(latest, response)).toBe(latest);
  expect(updateAiTrace(null, response)).toBeNull();
});

it('解析失败时仍显示本次模型原文', () => {
  const start = updateAiTrace(null, { id: 'a', stage: 'started' });
  const result = updateAiTrace(start, { id: 'a', stage: 'response', content: 'raw' });
  expect(updateAiTrace(result, { id: 'a', stage: 'parse_failed', error: '格式错误' }))
    .toMatchObject({ result: 'raw', status: '格式错误' });
});
