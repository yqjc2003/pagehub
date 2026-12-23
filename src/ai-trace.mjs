export function updateAiTrace(current, event) {
  if (!event?.id) return current;
  if (event.stage === 'started') {
    return {
      id: event.id,
      label: `${new Date().toLocaleTimeString()} · ${event.model || 'AI 调用'}`,
      prompt: event.prompt || '',
      reasoning: '',
      result: '',
      status: event.thinking_disabled ? '正在关闭思考后重试…' : '调用中…',
    };
  }
  if (current?.id !== event.id) return current;
  if (event.stage === 'response') {
    return {
      ...current,
      reasoning: event.reasoning || '',
      result: event.content || '',
      status: `已收到模型结果（结束状态：${event.finish_reason || '未知'}）`,
    };
  }
  if (event.stage === 'failed' || event.stage === 'parse_failed') {
    return { ...current, status: event.error || '调用未完成。', result: current.result || event.error || '' };
  }
  return current;
}
