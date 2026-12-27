import { describe, expect, it } from 'vitest';
import { actorLabel, formatRelativeTime, modalityLabel, sourceLabel, statusLabel } from './format';

describe('human-readable labels and times', () => {
  it('maps modality to plain Chinese distinctions', () => {
    expect(modalityLabel('actual')).toBe('实际发生');
    expect(modalityLabel('planned')).toBe('计划/打算');
    expect(modalityLabel('hypothetical')).toBe('假设情景');
    expect(modalityLabel('reported')).toBe('他人转述');
  });

  it('maps status values to clear labels', () => {
    expect(statusLabel('active')).toBe('生效中');
    expect(statusLabel('contested')).toBe('有争议');
    expect(statusLabel('candidate')).toBe('候选');
    expect(statusLabel('superseded')).toBe('已被取代');
  });

  it('marks external untrusted source clearly', () => {
    expect(sourceLabel('web_untrusted', 'external_untrusted')).toBe('外部不可信来源');
    expect(sourceLabel('user_direct', 'owner_verified')).toBe('你的直接陈述');
  });

  it('formats actor labels without technical prefixes', () => {
    expect(actorLabel('local:owner')).toBe('手动记录');
    expect(actorLabel('agent:claude-code')).toBe('claude-code');
  });

  it('computes deterministic relative time buckets', () => {
    const now = new Date('2026-12-27T12:00:00Z').getTime();
    expect(formatRelativeTime('2026-12-27T11:59:55Z', now)).toBe('5 秒前');
    expect(formatRelativeTime('2026-12-27T11:55:00Z', now)).toBe('5 分钟前');
    expect(formatRelativeTime('2026-12-27T10:00:00Z', now)).toBe('2 小时前');
    expect(formatRelativeTime('2026-12-24T12:00:00Z', now)).toBe('3 天前');
    expect(formatRelativeTime('2026-12-20T12:00:00Z', now)).toContain('2026-12-20');
  });
});
